//! Finishing a background PDF open, and opening files LiteMark is given.

use super::commands::PdfOpenStart;
use super::*;
use gpui::TestAppContext;

// gpui's prelude brings its own `test` attribute into scope, which shadows
// Rust's `#[test]`. Pin the std one so these stay ordinary unit tests.
use ::core::prelude::v1::test as std_test;

fn extracted() -> Result<(String, usize), String> {
    Ok(("## Page 1\n\ntext".into(), 1))
}

#[std_test]
fn finished_pdf_takes_over_only_the_tab_it_was_opened_from() {
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("note", cx));
    view.update(cx, |app, cx| {
        let note = app.active_tab_id.clone();

        // Still on the same tab, nothing else toasted: the PDF opens.
        app.show_toast("Opening a.pdf…", cx);
        let started = PdfOpenStart {
            tab_id: note.clone(),
            toast_epoch: app.toast_epoch,
        };
        app.finish_pdf_open("a.pdf".into(), "/x/a.pdf".into(), extracted(), &started, cx);
        assert_ne!(app.active_tab_id, note);
        assert!(app.show_pdf_modal);
        assert_eq!(app.saved_toast, None);

        // The user moved to another tab and saved meanwhile.
        app.show_pdf_modal = false;
        app.active_tab_id = note.clone();
        app.show_toast("Opening b.pdf…", cx);
        let started = PdfOpenStart {
            tab_id: "some-other-tab".into(),
            toast_epoch: app.toast_epoch,
        };
        let pdf_tab = app.tabs.len();
        app.finish_pdf_open("b.pdf".into(), "/x/b.pdf".into(), extracted(), &started, cx);
        assert_eq!(app.active_tab_id, note, "focus stays where the user is");
        assert!(!app.show_pdf_modal);
        assert_eq!(
            app.tabs[pdf_tab].title, "b.pdf",
            "the PDF still opens, in the background"
        );
        assert_eq!(
            app.saved_toast.as_deref(),
            Some("Opened b.pdf in a new tab")
        );

        // Already open in a tab: no new tab, so no "new tab" toast.
        app.show_toast("Opening b.pdf…", cx);
        let started = PdfOpenStart {
            tab_id: "some-other-tab".into(),
            toast_epoch: app.toast_epoch,
        };
        app.finish_pdf_open("b.pdf".into(), "/x/b.pdf".into(), extracted(), &started, cx);
        assert_eq!(app.saved_toast, None);

        // A newer toast (here "Saved") is kept when the extraction ends.
        app.show_toast("Opening c.pdf…", cx);
        let started = PdfOpenStart {
            tab_id: note.clone(),
            toast_epoch: app.toast_epoch,
        };
        app.show_toast("Saved note", cx);
        app.finish_pdf_open(
            "c.pdf".into(),
            "/x/c.pdf".into(),
            Err("bad".into()),
            &started,
            cx,
        );
        assert_eq!(app.saved_toast.as_deref(), Some("Saved note"));
    });
}

#[std_test]
fn several_files_each_open_in_a_tab() {
    let dir = std::env::temp_dir().join(format!("litemark-open-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Three PDFs too: only one is read at a time, and the others used to be
    // dropped.
    let pdf = crate::markdown::pdf_export::export_to_pdf(
        "page",
        "A page of text.",
        FileType::Markdown,
        Default::default(),
        None,
        None,
    );
    let pdf = pdf.unwrap().bytes;
    let names = ["a.md", "b.md", "one.pdf", "two.pdf", "three.pdf"];
    for name in names {
        let bytes = if name.ends_with(".pdf") {
            &pdf[..]
        } else {
            name.as_bytes()
        };
        std::fs::write(dir.join(name), bytes).unwrap();
    }

    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("note", cx));
    view.update(cx, |app, cx| {
        for name in names {
            app.open_path(dir.join(name), cx);
        }
        // The message names the file it is about, also when asked again.
        let toast = |app: &LiteMarkApp| app.saved_toast.clone().unwrap();
        assert_eq!(toast(app), "three.pdf will open after the PDF before it");
        app.open_path(dir.join("one.pdf"), cx);
        assert_eq!(toast(app), "Still opening one.pdf…");
    });
    cx.run_until_parked();
    let open = view.read_with(cx, |app, _| {
        let paths = app.tabs.iter().filter_map(|tab| tab.file_path.clone());
        paths.collect::<Vec<_>>()
    });
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(open, names.map(|name| dir.join(name)));
}

#[std_test]
fn a_folder_given_at_launch_is_shown_in_the_sidebar() {
    let dir = std::env::temp_dir().join(format!("litemark-open-dir-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.md"), "a").unwrap();

    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("note", cx));
    view.update(cx, |app, _| {
        app.show_sidebar = false;
        let tabs = app.tabs.len();
        app.open_folder(dir.clone());
        assert!(app.show_sidebar);
        assert_eq!(app.workspace.folder_path, dir);
        assert_eq!(app.workspace.files.len(), 1);
        assert_eq!((app.tabs.len(), &app.error_message), (tabs, &None));
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[std_test]
fn a_file_open_under_another_name_is_not_opened_twice() {
    let dir = std::env::temp_dir().join(format!("litemark-open-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.md"), "a").unwrap();
    std::fs::write(dir.join("b.md"), "b").unwrap();
    std::os::unix::fs::symlink(dir.join("a.md"), dir.join("link.md")).unwrap();

    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("note", cx));
    view.update(cx, |app, cx| {
        for name in ["a.md", "b.md", "link.md"] {
            app.open_path(dir.join(name), cx);
        }
        let open = app.tabs.iter().filter_map(|tab| tab.file_path.clone());
        assert_eq!(
            open.collect::<Vec<_>>(),
            [dir.join("a.md"), dir.join("b.md")]
        );
        // The tab it was open in is the one shown.
        let active = app.active_tab().and_then(|tab| tab.file_path.clone());
        assert_eq!(active, Some(dir.join("a.md")));
    });
    let _ = std::fs::remove_dir_all(&dir);
}
