//! Ctrl/Cmd+click on a link: web and email links go to the OS; links to
//! other notes, and to headings, are followed inside LiteMark.

use super::*;
use crate::model::outline::find_heading_anchor;

impl LiteMarkApp {
    /// Follow the link `url` written in the active note.
    pub(super) fn follow_link(&mut self, url: &str, cx: &mut Context<Self>) {
        // Relative links resolve from the note's own folder; an untitled
        // note has none yet, so from the workspace folder.
        let base = self
            .active_tab()
            .and_then(|tab| tab.file_path.as_deref())
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.workspace.folder_path.clone());
        // An empty folder would resolve from the process's working
        // directory; with none, relative links are refused instead.
        let base = (!base.as_os_str().is_empty()).then_some(base.as_path());
        match link_action(url, base) {
            LinkAction::Web(target) => cx.open_url(&target),
            LinkAction::Heading(heading) => self.jump_to_anchor(&heading, cx),
            LinkAction::Note { path, heading } => self.open_note_link(path, heading, cx),
            LinkAction::Blocked(shown) => self.show_error(format!(
                "LiteMark opens web (http, https) and email (mailto) links, and links \
                 to notes, text, code and PDF files. Blocked: {shown}"
            )),
        }
        cx.notify();
    }

    /// Open the note at `path` in a tab (or switch to it), then scroll to
    /// `heading` when the link named one.
    fn open_note_link(&mut self, path: PathBuf, heading: Option<String>, cx: &mut Context<Self>) {
        let path = self.resolve_note_link_parent(path);
        if !path.is_file() {
            self.show_error(format!(
                "Couldn't open the link: {} doesn't exist.",
                path.display()
            ));
            return;
        }
        if is_pdf_path(&path) {
            self.open_path(path, cx);
            return;
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled.md".into());
        self.read_note_then(path.clone(), cx, move |this, result, cx| {
            match result {
                Ok(loaded) => {
                    let file_id = this
                        .workspace
                        .files
                        .iter()
                        .find(|file| file.path == path)
                        .map(|file| file.id.clone());
                    this.open_loaded_note(name, loaded, Some(path), file_id);
                    if let Some(heading) = heading {
                        this.jump_to_anchor(&heading, cx);
                    }
                }
                Err(err) => this.show_error(err),
            }
            cx.notify();
        });
    }

    /// Resolve `..` through the filesystem, since it can follow a symlink.
    /// Prefer an existing tab or workspace spelling of the resolved path.
    fn resolve_note_link_parent(&self, path: PathBuf) -> PathBuf {
        if !path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
        {
            return path;
        }
        let Some((parent, name)) = path.parent().zip(path.file_name()) else {
            return path;
        };
        let Ok(parent) = dunce::canonicalize(parent) else {
            return path;
        };
        let resolved = parent.join(name);
        self.tabs
            .iter()
            .filter_map(|tab| tab.file_path.as_deref())
            .chain(self.workspace.files.iter().map(|file| file.path.as_path()))
            .filter(|candidate| candidate.file_name() == Some(name))
            .find(|candidate| {
                *candidate == resolved.as_path()
                    || candidate
                        .parent()
                        .and_then(|dir| dunce::canonicalize(dir).ok())
                        .as_ref()
                        == Some(&parent)
            })
            .map_or(resolved, Path::to_path_buf)
    }

    /// Put the caret on the heading `#fragment` names in the active note.
    pub(super) fn jump_to_anchor(&mut self, fragment: &str, cx: &mut Context<Self>) {
        let headings = self.outline_headings();
        match find_heading_anchor(&headings, fragment) {
            Some(offset) => self.jump_to_heading(offset),
            None => self.show_toast(
                format!("No heading \u{201c}{fragment}\u{201d} in this note"),
                cx,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test as std_test;
    use gpui::TestAppContext;

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("litemark-note-links-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("sub")).unwrap();
            std::fs::write(
                root.join("index.md"),
                "# Index\n\n[Meeting](sub/meeting.md#decisions)\n\n## Later\n\ntext\n",
            )
            .unwrap();
            std::fs::write(
                root.join("sub").join("meeting.md"),
                "# Meeting\n\nintro\n\n## Decisions\n\nship it\n",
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

    fn open_index(app: &mut LiteMarkApp, root: &Path) {
        let path = root.join("index.md");
        app.open_loaded_tab(
            "index.md".into(),
            read_note(&path).unwrap(),
            Some(path),
            None,
        );
    }

    #[std_test]
    fn a_link_opens_the_other_note_at_its_heading() {
        let fixture = Fixture::new("open");
        let mut cx = TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
        view.update(cx, |app, cx| {
            open_index(app, &fixture.root);
            app.follow_link("sub/meeting.md#decisions", cx);
            let tab = app.active_tab().unwrap();
            assert_eq!(
                tab.file_path.as_deref(),
                Some(fixture.root.join("sub").join("meeting.md").as_path())
            );
            let heading = tab.content.find("## Decisions").unwrap();
            assert_eq!(tab.selection_range(), heading..heading);
            assert!(app.error_message.is_none());
        });
    }

    #[std_test]
    fn a_heading_link_moves_within_the_note() {
        let fixture = Fixture::new("heading");
        let mut cx = TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
        view.update(cx, |app, cx| {
            open_index(app, &fixture.root);
            app.follow_link("#later", cx);
            let tab = app.active_tab().unwrap();
            let heading = tab.content.find("## Later").unwrap();
            assert_eq!(tab.selection_range(), heading..heading);
        });
    }

    #[std_test]
    fn a_missing_or_blocked_target_says_why() {
        let fixture = Fixture::new("missing");
        let mut cx = TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
        view.update(cx, |app, cx| {
            open_index(app, &fixture.root);
            let tabs = app.tabs.len();
            app.follow_link("gone.md", cx);
            assert!(app
                .error_message
                .as_deref()
                .unwrap()
                .contains("doesn't exist"));
            app.error_message = None;
            app.follow_link(r"\\host\share\x.md", cx);
            assert!(app.error_message.as_deref().unwrap().contains("Blocked"));
            assert_eq!(app.tabs.len(), tabs);
        });
    }

    #[std_test]
    fn a_dot_dot_link_switches_to_the_open_tab_and_keeps_its_edits() {
        let fixture = Fixture::new("dotdot");
        let mut cx = TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
        view.update(cx, |app, cx| {
            open_index(app, &fixture.root);
            let index_id = app.active_tab_id.clone();
            let index = app.active_tab_mut().unwrap();
            index.content.push_str(
                "unsaved
",
            );
            index.is_modified = true;
            app.follow_link("sub/meeting.md", cx);
            let tabs = app.tabs.len();

            app.follow_link("../index.md", cx);
            assert_eq!(app.tabs.len(), tabs, "no duplicate tab");
            assert_eq!(app.active_tab_id, index_id);
            assert!(app.active_tab().unwrap().content.ends_with(
                "unsaved
"
            ));
        });
    }

    #[cfg(unix)]
    #[std_test]
    fn a_parent_link_follows_the_symlink_before_climbing() {
        let fixture = Fixture::new("symlink-parent");
        let real_parent = fixture.root.join("real");
        let real_sub = real_parent.join("child");
        std::fs::create_dir_all(&real_sub).unwrap();
        std::fs::write(real_parent.join("index.md"), "# Target").unwrap();
        std::os::unix::fs::symlink(real_sub, fixture.root.join("alias")).unwrap();

        let mut cx = TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
        view.update(cx, |app, cx| {
            open_index(app, &fixture.root);
            app.follow_link("alias/../index.md", cx);
            let tab = app.active_tab().unwrap();
            assert_eq!(tab.content, "# Target");
            let expected = dunce::canonicalize(&real_parent).unwrap().join("index.md");
            assert_eq!(tab.file_path.as_deref(), Some(expected.as_path()));
        });
    }
}
