//! Ctrl+S writes on a background thread without losing or reordering edits.

use super::tabs::AsyncSave;
use super::*;
use gpui::TestAppContext;

use ::core::prelude::v1::test as std_test;

fn fresh_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("litemark-asave-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn open(app: &mut LiteMarkApp, root: &Path, path: &Path) {
    app.workspace = scan_workspace_dir(root, true).into();
    let file = app
        .workspace
        .files
        .iter()
        .find(|file| file.path == path)
        .cloned()
        .unwrap();
    app.open_loaded_tab(
        file.name.clone(),
        read_note(&file.path).unwrap(),
        Some(file.path.clone()),
        Some(file.id.clone()),
    );
}

#[std_test]
fn ctrl_s_returns_before_the_file_is_written_and_then_saves_it() {
    let root = fresh_root("basic");
    let path = root.join("n.md");
    std::fs::write(&path, "old\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        open(app, &root, &path);
        app.active_tab_mut().unwrap().edit(0..0, "new ");
        app.handle_save(cx);
        // The write hasn't happened yet; the note already shows as saved.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old\n");
        assert!(!app.active_tab().unwrap().is_modified);
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new old\n");
        let id = app.active_tab_id.clone();
        assert_eq!(app.disk_change_for(&id), DiskChange::Unchanged);
        assert!(app.saves_in_flight.is_empty());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn typing_while_saving_stays_modified_and_the_disk_version_is_the_snapshot() {
    let root = fresh_root("typing");
    let path = root.join("n.md");
    std::fs::write(&path, "a\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        open(app, &root, &path);
        app.active_tab_mut().unwrap().edit(0..0, "one ");
        app.handle_save(cx);
        // Typed after the snapshot was taken.
        app.active_tab_mut().unwrap().edit(0..0, "two ");
    });
    cx.run_until_parked();
    view.update(cx, |app, cx| {
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one a\n");
        assert!(
            app.active_tab().unwrap().is_modified,
            "later edit is unsaved"
        );
        // The recorded version is the file as written, so the next save
        // sees no outside change.
        let id = app.active_tab_id.clone();
        assert_eq!(app.disk_change_for(&id), DiskChange::Unchanged);
        app.handle_save(cx);
    });
    cx.run_until_parked();
    view.update(cx, |_, _| {
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two one a\n");
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn a_second_ctrl_s_while_saving_writes_after_the_first() {
    let root = fresh_root("twice");
    let path = root.join("n.md");
    std::fs::write(&path, "a\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        open(app, &root, &path);
        app.active_tab_mut().unwrap().edit(0..0, "1 ");
        app.handle_save(cx);
        app.active_tab_mut().unwrap().edit(0..0, "2 ");
        app.handle_save(cx); // queued behind the first
        let id = app.active_tab_id.clone();
        // A synchronous save of the same note refuses rather than race it.
        assert!(app.save_tab(&id).is_err());
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "2 1 a\n");
        assert!(!app.active_tab().unwrap().is_modified);
        assert!(app.saves_in_flight.is_empty() && app.resave_after.is_empty());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn closing_the_window_waits_for_the_write() {
    let root = fresh_root("close");
    let path = root.join("n.md");
    std::fs::write(&path, "a\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        open(app, &root, &path);
        app.active_tab_mut().unwrap().edit(0..0, "x ");
        app.handle_save(cx);
        app.request_close_window();
        assert!(!app.allow_window_close, "must not close mid-write");
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "x a\n");
        assert!(app.allow_window_close, "closes once the write is done");
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn a_small_note_opens_at_once() {
    let root = fresh_root("readsmall");
    let path = root.join("n.md");
    std::fs::write(&path, "small\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        app.open_path(path.clone(), cx);
        assert_eq!(app.active_tab().unwrap().content, "small\n");
        assert!(app.note_loading.is_none());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn big_notes_open_in_the_background_one_after_another() {
    let root = fresh_root("readbig");
    let path = root.join("big.md");
    let other = root.join("other.md");
    std::fs::write(&path, "big note\n").unwrap();
    std::fs::write(&other, "other\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        app.async_read_bytes = 0; // every note counts as big
        let before = app.tabs.len();
        app.open_path(path.clone(), cx);
        assert_eq!(app.tabs.len(), before, "not opened yet");
        assert_eq!(app.note_loading.as_deref(), Some(path.as_path()));
        // A second note arriving meanwhile waits its turn; it isn't dropped.
        app.open_path(other.clone(), cx);
        assert_eq!(app.read_queue.len(), 1);
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert!(app.note_loading.is_none() && app.read_queue.is_empty());
        let open: Vec<_> = app
            .tabs
            .iter()
            .filter_map(|t| t.file_path.clone())
            .collect();
        assert!(open.contains(&path) && open.contains(&other), "{open:?}");
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn reopening_a_modified_note_does_not_read_its_file() {
    let root = fresh_root("readmod");
    let path = root.join("n.md");
    std::fs::write(&path, "disk\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        app.open_path(path.clone(), cx);
        app.active_tab_mut().unwrap().edit(0..0, "mine ");
        app.async_read_bytes = 0;
        app.open_path(path.clone(), cx);
        // No background read, and the unsaved edit is kept.
        assert!(app.note_loading.is_none());
        assert_eq!(app.active_tab().unwrap().content, "mine disk\n");
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn moving_or_trashing_a_note_that_is_still_saving_is_refused() {
    let root = fresh_root("busy");
    std::fs::create_dir_all(root.join("dest")).unwrap();
    let path = root.join("n.md");
    std::fs::write(&path, "a\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        open(app, &root, &path);
        app.refresh_workspace_ids();
        app.active_tab_mut().unwrap().edit(0..0, "x ");
        app.handle_save(cx);
        let file_id = app
            .workspace
            .files
            .iter()
            .find(|f| f.path == path)
            .unwrap()
            .id
            .clone();
        let dest_id = app.workspace.folders[0].id.clone();
        let outcome = app.move_or_copy_note(&file_id, Some(dest_id.to_string()), false, false);
        assert!(matches!(outcome, DropOutcome::Failed(_)), "move must wait");
        app.trash_file(&file_id, cx);
        // Still listed and open: the trash was refused, not started.
        assert!(app.workspace.files.iter().any(|f| f.path == path));
    });
    cx.run_until_parked();
    // The save landed at the original path and nothing recreated or moved it.
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "x a\n");
    assert!(!root.join("dest").join("n.md").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn a_tab_closed_mid_save_closes_after_the_write_lands() {
    let root = fresh_root("closetab");
    let path = root.join("n.md");
    let other = root.join("o.md");
    std::fs::write(&path, "a\n").unwrap();
    std::fs::write(&other, "o\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        open(app, &root, &other);
        open(app, &root, &path);
        app.active_tab_mut().unwrap().edit(0..0, "x ");
        app.handle_save(cx);
        let id = app.active_tab_id.clone();
        app.handle_close_tab(id.clone());
        assert!(
            app.tabs.iter().any(|t| t.id == id),
            "kept until the write lands"
        );
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "x a\n");
        assert!(app
            .tabs
            .iter()
            .all(|t| t.file_path.as_deref() != Some(path.as_path())));
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn a_tab_closed_mid_save_still_closes_after_a_second_ctrl_s() {
    let root = fresh_root("closeresave");
    let path = root.join("n.md");
    let other = root.join("o.md");
    std::fs::write(&path, "a\n").unwrap();
    std::fs::write(&other, "o\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        open(app, &root, &other);
        open(app, &root, &path);
        app.active_tab_mut().unwrap().edit(0..0, "x ");
        app.handle_save(cx);
        let id = app.active_tab_id.clone();
        app.handle_close_tab(id);
        app.handle_save(cx);
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "x a\n");
        assert!(app
            .tabs
            .iter()
            .all(|t| t.file_path.as_deref() != Some(path.as_path())));
        assert!(app.close_after_save.is_empty());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn a_tab_closed_mid_save_stays_open_when_the_save_conflicts() {
    let root = fresh_root("closeconflict");
    let path = root.join("n.md");
    let other = root.join("o.md");
    std::fs::write(&path, "a\n").unwrap();
    std::fs::write(&other, "o\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        open(app, &root, &other);
        open(app, &root, &path);
        app.active_tab_mut().unwrap().edit(0..0, "x ");
        app.handle_save(cx);
        let id = app.active_tab_id.clone();
        app.handle_close_tab(id);
        // Someone else changes the file before the background check runs.
        std::fs::write(&path, "theirs\n").unwrap();
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        let tab = app
            .tabs
            .iter()
            .find(|t| t.file_path.as_deref() == Some(path.as_path()));
        let tab = tab.expect("the unsaved note must not be closed");
        assert!(tab.is_modified);
        assert_eq!(tab.content, "x a\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs\n");
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn reopening_a_note_that_is_saving_keeps_the_text_being_saved() {
    let root = fresh_root("reopen");
    let path = root.join("n.md");
    std::fs::write(&path, "old\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        open(app, &root, &path);
        app.active_tab_mut().unwrap().edit(0..0, "new ");
        app.handle_save(cx);
        // A sidebar click while the write is in flight reads the old file.
        app.open_path(path.clone(), cx);
        assert_eq!(app.active_tab().unwrap().content, "new old\n");
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert_eq!(app.active_tab().unwrap().content, "new old\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new old\n");
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn a_big_note_removed_while_loading_is_not_opened() {
    let root = fresh_root("readgone");
    let path = root.join("big.md");
    std::fs::write(&path, "big\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        app.async_read_bytes = 0;
        app.open_path(path.clone(), cx);
        // Renamed or trashed while the read is queued.
        std::fs::rename(&path, root.join("moved.md")).unwrap();
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert!(app
            .tabs
            .iter()
            .all(|t| t.file_path.as_deref() != Some(path.as_path())));
        assert!(app.error_message.is_some());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn trashing_a_note_drops_a_scan_that_started_before_it() {
    let root = fresh_root("trashscan");
    let path = root.join("n.md");
    std::fs::write(&path, "a\n").unwrap();
    std::fs::write(root.join("keep.md"), "k\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        app.workspace = scan_workspace_dir(&root, true).into();
        app.refresh_workspace_ids();
        app.request_rescan();
        app.start_requested_rescan(cx);
        let before = app.scan_generation;
        let id = app
            .workspace
            .files
            .iter()
            .find(|f| f.path == path)
            .unwrap()
            .id
            .clone();
        app.trash_file(&id, cx);
        assert!(app.scan_generation > before);
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        // The older scan saw the note; it must not bring it back.
        assert!(app.workspace.files.iter().all(|f| f.path != path));
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// A Save As over the file still being written could land first, and the
/// older text then replaced it while the note showed as saved.
#[std_test]
fn save_as_waits_for_a_save_that_is_still_running() {
    let root = fresh_root("saveas");
    let path = root.join("n.md");
    std::fs::write(&path, "a\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        open(app, &root, &path);
        app.active_tab_mut().unwrap().edit(0..0, "x ");
        app.handle_save(cx);
        app.handle_save_as(cx);
        let error = app.error_message.clone().unwrap_or_default();
        assert!(error.contains("Still saving"), "{error:?}");
    });
    cx.run_until_parked();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "x a\n");
    let _ = std::fs::remove_dir_all(&root);
}

/// The text isn't there yet, so Save As wrote an empty file.
#[std_test]
fn save_as_is_refused_while_a_note_is_loading() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        app.active_tab_mut().unwrap().deferred_load = true;
        app.handle_save_as(cx);
        let error = app.error_message.clone().unwrap_or_default();
        assert!(error.contains("still loading"), "{error:?}");
    });
}

/// Copying a note into another workspace mid-save gives its tab a new file.
/// A Ctrl+S from then on was dropped when the old file's write ended.
#[std_test]
fn ctrl_s_after_a_note_moved_to_another_file_mid_save_is_kept() {
    let root = fresh_root("moved");
    let other = fresh_root("moved-to");
    let path = root.join("n.md");
    std::fs::write(&path, "a\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        open(app, &root, &path);
        app.active_tab_mut().unwrap().edit(0..0, "1 ");
        app.handle_save(cx);
        app.apply_workspace_switch(other.clone(), Some(path.clone()));
        app.active_tab_mut().unwrap().edit(0..0, "2 ");
        app.handle_save(cx);
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "1 a\n");
        let copy = app.active_tab().unwrap().file_path.clone().unwrap();
        assert!(copy.starts_with(&other), "{copy:?}");
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "2 1 a\n");
        assert!(!app.active_tab().unwrap().is_modified);
    });
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
}

/// The file is deleted between two Ctrl+S: the second one asks, as it would
/// on its own, and a close waiting for it doesn't drop the note.
#[std_test]
fn a_queued_ctrl_s_asks_when_the_file_is_gone() {
    let root = fresh_root("gone");
    let path = root.join("n.md");
    std::fs::write(&path, "a\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        open(app, &root, &path);
        let id = app.active_tab_id.clone();
        let version = app.active_tab().unwrap().disk_version.clone();
        app.resave_after.insert(id.clone());
        app.close_after_save.insert(id.clone());
        std::fs::remove_file(&path).unwrap();
        app.finish_async_save(&id, &path, "n.md", AsyncSave::Saved(version), cx);
        assert!(matches!(
            app.prompt,
            Some(Prompt::ExternalChange { deleted: true, .. })
        ));
        assert!(app
            .active_tab()
            .is_some_and(|t| t.id == id && t.is_modified));
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// "Save changes before closing?" replaced the question about the conflict.
#[std_test]
fn closing_the_window_keeps_the_question_about_a_conflict() {
    let root = fresh_root("closewin");
    let path = root.join("n.md");
    std::fs::write(&path, "a\n").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        open(app, &root, &path);
        app.active_tab_mut().unwrap().edit(0..0, "x ");
        app.handle_save(cx);
        app.request_close_window();
        std::fs::write(&path, "theirs\n").unwrap();
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert!(matches!(app.prompt, Some(Prompt::ExternalChange { .. })));
        assert!(!app.allow_window_close && !app.close_when_saved);
        assert_eq!(app.active_tab().unwrap().content, "x a\n");
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// Messages set outside an input handler stayed unseen until something else
/// redrew the window.
#[std_test]
fn messages_redraw_the_window() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    let drawn = Rc::new(std::cell::Cell::new(0));
    let _watch = cx.update(|_, cx| {
        let drawn = drawn.clone();
        cx.observe(&view, move |_, _| drawn.set(drawn.get() + 1))
    });
    cx.run_until_parked();
    drawn.set(0);
    view.update(cx, |app, cx| app.show_toast("hello", cx));
    assert_eq!(drawn.replace(0), 1, "a toast");
    view.update(cx, |app, cx| app.delete_selected(cx));
    assert_eq!(drawn.replace(0), 1, "delete with nothing to delete");
    view.update(cx, |app, cx| {
        let closed = app.optimistic_close_tabs(|_| false);
        app.finish_trash(Err("no".into()), closed, None, cx)
    });
    assert!(drawn.get() > 0, "a failed trash");
}

#[std_test]
fn switching_between_loading_notes_reads_each_file_once() {
    let root = fresh_root("readonce");
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        let mut ids = Vec::new();
        for name in ["a.md", "b.md"] {
            let path = root.join(name);
            std::fs::write(&path, "text\n").unwrap();
            open(app, &root, &path);
            app.active_tab_mut().unwrap().deferred_load = true;
            ids.push(app.active_tab_id.clone());
        }
        app.async_read_bytes = 0;
        for id in [&ids[0], &ids[1], &ids[0], &ids[1]] {
            app.activate_tab(id.clone());
            app.ensure_active_tab_loaded(cx);
        }
        // One file is being read and the other waits.
        assert!(app.note_loading.is_some());
        assert_eq!(app.read_queue.len(), 1);
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert!(app.tabs.iter().all(|tab| !tab.deferred_load));
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// A queued PDF that is open by the time its turn comes needs no reading, so
/// nothing was left to start the one after it.
#[std_test]
fn a_queued_pdf_that_is_already_open_does_not_block_the_next() {
    let root = fresh_root("pdfqueue");
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        let open = root.join("open.pdf");
        app.open_loaded_tab("open.pdf".into(), "text".into(), Some(open.clone()), None);
        app.open_path(root.join("first.pdf"), cx);
        app.pdf_queue.extend([open, root.join("last.pdf")]);
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert!(app.pdf_queue.is_empty() && app.pdf_opening.is_none());
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// The first key after the name box opens goes through the editor. The box
/// showed it, but its Save button used the name without it.
#[std_test]
fn the_first_key_typed_into_the_name_box_counts() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            let id = app.active_tab_id.clone();
            app.begin_save_naming(&id, cx);
            app.field_focus = TextInput::Rename;
            assert!(app.forward_keystroke_to_field("z", window, cx));
            assert!(app.rename_value.contains('z'), "{:?}", app.rename_value);
        })
    });
}

#[std_test]
fn switching_tabs_searches_the_tab_switched_to() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("none here", cx));
    view.update(cx, |app, _| {
        let first = app.active_tab_id.clone();
        app.open_loaded_tab("b.md".into(), "word word".into(), None, None);
        app.show_find_replace = true;
        app.find_term = "word".into();
        app.refresh_find();
        assert_eq!(app.find_hits.len(), 2);
        app.activate_tab(first);
        assert_eq!(app.find_hits.len(), 0);
    });
}

/// Save As offered a PDF's own name, and accepting it replaced the PDF with
/// its text.
#[std_test]
fn save_as_does_not_write_text_over_a_pdf() {
    let root = fresh_root("pdf");
    let pdf = root.join("doc.pdf");
    std::fs::write(&pdf, "%PDF-1.7").unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        app.open_loaded_tab("doc.pdf".into(), "text".into(), Some(pdf.clone()), None);
        // As `finish_pdf_open` leaves it.
        let tab = app.active_tab_mut().unwrap();
        tab.file_type = FileType::Pdf;
        tab.disk_version = None;
        app.handle_save(cx);
        assert!(app.prompt.is_none() && !app.active_tab().unwrap().is_modified);
        app.error_message = None;
        app.save_active_as(pdf.clone(), cx);
        assert!(app.error_message.is_some());
        assert_eq!(std::fs::read_to_string(&pdf).unwrap(), "%PDF-1.7");
        let copy = root.join("doc.md");
        app.save_active_as(copy.clone(), cx);
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "text");
    });
    let _ = std::fs::remove_dir_all(&root);
}
