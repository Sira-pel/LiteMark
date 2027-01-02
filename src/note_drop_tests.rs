//! Copying a note into another folder from the sidebar.

use super::*;
use gpui::TestAppContext;

// `use gpui::*` in this crate re-exports a `test` attribute that is not
// Rust's `#[test]`. Pin the std one so these stay ordinary unit tests.
use ::core::prelude::v1::test as std_test;

#[std_test]
fn opening_a_copied_note_shows_its_content() {
    let root = std::env::temp_dir().join(format!("litemark-copy-open-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("dest")).unwrap();
    let text = "# Copied\n\nBody that must survive.\n";
    std::fs::write(root.join("note.md"), text).unwrap();

    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, _cx| {
        app.workspace = scan_workspace_dir(&root, true).into();
        app.refresh_workspace_ids();
        let file_id = app.workspace.files[0].id.clone();
        let folder_id = app.workspace.folders[0].id.clone();

        let outcome = app.move_or_copy_note(&file_id, Some(folder_id.to_string()), true, true);
        assert!(matches!(outcome, DropOutcome::Done(_)));

        let tab = app.active_tab().expect("copy opened in a tab");
        assert_eq!(
            tab.file_path.as_deref(),
            Some(root.join("dest").join("note.md").as_path())
        );
        assert_eq!(tab.content, text);
    });

    let _ = std::fs::remove_dir_all(&root);
}

/// Dropping several rows scanned the workspace once for each of them.
#[std_test]
fn dropping_several_rows_scans_the_workspace_once() {
    for copy in [false, true] {
        let root =
            std::env::temp_dir().join(format!("litemark-drop-many-{copy}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["dest", "sub"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for note in ["a.md", "b.md", "sub/c.md"] {
            std::fs::write(root.join(note), note).unwrap();
        }
        let mut cx = TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
        view.update(cx, |app, cx| {
            app.workspace = scan_workspace_dir(&root, true).into();
            app.refresh_workspace_ids();
            let id = |name: &str| {
                let folder = app.workspace.folders.iter().find(|f| f.name == name);
                folder.unwrap().id.to_string()
            };
            let (dest, sub) = (id("dest"), id("sub"));
            let mut rows: Vec<_> = (app.workspace.files.iter())
                .filter(|file| file.folder_id.is_none())
                .map(|file| SidebarTarget::File(file.id.clone()))
                .collect();
            assert_eq!(rows.len(), 2);
            rows.push(SidebarTarget::Folder(sub));
            let before = app.scan_generation;
            app.handle_drop_items(rows, Some(dest), copy, cx);
            assert_eq!(app.scan_generation - before, 1);
            let listed = |path: &str| {
                let path = root.join(path);
                app.workspace.files.iter().any(|file| file.path == path)
            };
            for note in ["a.md", "b.md", "sub/c.md"] {
                assert!(listed(&format!("dest/{note}")), "{note}");
                assert_eq!(listed(note), copy, "{note}");
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[std_test]
fn resaving_a_listed_note_does_not_rescan_the_workspace() {
    // F17: Ctrl+S on a note the sidebar already lists used to rescan the
    // whole tree on the UI thread. A file added behind the app's back is the
    // tell: it shows up only if a rescan ran.
    let root = std::env::temp_dir().join(format!("litemark-resave-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let note = root.join("note.md");
    std::fs::write(&note, "old").unwrap();

    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, _cx| {
        app.workspace = scan_workspace_dir(&root, true).into();
        app.refresh_workspace_ids();
        let file_id = app.workspace.files[0].id.clone();
        app.open_loaded_tab(
            "note.md".into(),
            "old".into(),
            Some(note.clone()),
            Some(file_id.clone()),
        );
        std::fs::write(root.join("outside.md"), "added elsewhere").unwrap();

        let id = app.active_tab_id.clone();
        app.active_tab_mut().unwrap().content = "new".into();
        app.save_tab(&id).expect("save");
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "new");
        assert_eq!(app.workspace.files.len(), 1, "re-save must not rescan");
        assert_eq!(
            app.active_tab().unwrap().workspace_file_id.as_deref(),
            Some(file_id.as_str())
        );

        // A save that creates a file still rescans, so the new note is listed.
        app.open_loaded_tab("fresh.md".into(), "fresh".into(), None, None);
        let id = app.active_tab_id.clone();
        app.save_tab(&id).expect("save new");
        let mut names: Vec<_> = app.workspace.files.iter().map(|f| f.name.clone()).collect();
        names.sort();
        assert_eq!(names, ["fresh.md", "note.md", "outside.md"]);
    });

    let _ = std::fs::remove_dir_all(&root);
}

#[std_test]
fn not_now_switches_folder_without_copying_the_note() {
    let root = std::env::temp_dir().join(format!("litemark-notnow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (old, new) = (root.join("old"), root.join("new"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(old.join("note.md"), "text").unwrap();

    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        // Never touch the real settings file from a test.
        app.settings.save_blocked = Some("test".into());
        app.workspace = scan_workspace_dir(&old, true).into();
        app.refresh_workspace_ids();
        let id = app.workspace.files[0].id.clone();
        app.open_loaded_tab(
            "note.md".into(),
            "text".into(),
            Some(old.join("note.md")),
            Some(id),
        );
        app.prepare_workspace_switch(new.clone());
        assert!(matches!(app.prompt, Some(Prompt::SwitchWorkspace { .. })));
        app.answer_prompt("Not now", cx);
        assert_eq!(app.workspace.folder_path, new);
        assert_eq!(
            app.settings.workspace_folder.as_deref(),
            Some(new.as_path())
        );
    });
    assert!(!new.join("note.md").exists(), "Not now must not copy");

    let _ = std::fs::remove_dir_all(&root);
}
