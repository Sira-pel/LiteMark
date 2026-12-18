//! Ctrl/Cmd+click on a link: web and email links go to the OS; links to
//! other notes, and to headings, are followed inside LiteMark.

use super::*;
use crate::markdown::{InlineTagKind, LineKind};
use crate::model::outline::find_heading_anchor_in;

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

    /// Ctrl/Cmd+click on a wiki link (`[[Note]]`, `[[Note#Heading]]`,
    /// `[[Note|alias]]`) at `offset` of the active note. False when there is
    /// none there.
    pub(super) fn follow_wiki_link_at(&mut self, offset: usize, cx: &mut Context<Self>) -> bool {
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        if !tab.file_type.supports_markdown_features() {
            return false;
        }
        // Check the clicked line for a wiki link first so Ctrl+clicking plain
        // text in Raw mode never triggers a full-document Markdown parse.
        let Some((name, heading)) = crate::model::note_links::wiki_link_at(&tab.content, offset)
        else {
            return false;
        };
        let in_code_or_frontmatter = {
            let parsed = tab.parsed();
            parsed
                .resolve_line_at_offset(offset, &tab.content)
                .is_some_and(|line| {
                    matches!(
                        line.kind(),
                        LineKind::CodeFence { .. }
                            | LineKind::CodeLine
                            | LineKind::Frontmatter { .. }
                    ) || line.inline_pairs().any(|p| {
                        p.kind == InlineTagKind::Code
                            && offset >= p.inner.start
                            && offset <= p.inner.end
                    })
                })
        };
        if in_code_or_frontmatter {
            return false;
        }
        let source = tab
            .file_path
            .clone()
            .unwrap_or_else(|| self.workspace.folder_path.join("untitled.md"));
        let target = crate::model::note_links::LinkTarget::Wiki(name.clone());
        let found = self
            .links
            .names()
            .resolve(&source, &target)
            .map(Path::to_path_buf);
        match found {
            Some(path) => {
                let heading = heading.map(|h| crate::model::outline::heading_slug(&h));
                self.open_note_link(path, heading, cx);
            }
            None => self.show_error(format!(
                "No note named \u{201c}{name}\u{201d} in this workspace yet."
            )),
        }
        cx.notify();
        true
    }

    /// Open the note at `path` in a tab (or switch to it), then scroll to
    /// `heading` when the link named one.
    fn open_note_link(&mut self, path: PathBuf, heading: Option<String>, cx: &mut Context<Self>) {
        let path = self.resolve_note_link_path(path);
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
        let tab_ids = self.tab_ids.clone();
        self.read_note_then(path.clone(), cx, move |this, result, cx| {
            match result {
                Ok(loaded) => {
                    // A queued read may have waited behind another open of this note.
                    let path = if this.tab_ids == tab_ids {
                        path
                    } else {
                        this.resolve_note_link_path(path)
                    };
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Untitled.md".into());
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
    fn resolve_note_link_path(&self, path: PathBuf) -> PathBuf {
        let canonical_parent = path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
            .then(|| path.parent().and_then(|dir| dunce::canonicalize(dir).ok()))
            .flatten();
        let resolved = match canonical_parent.as_ref().zip(path.file_name()) {
            Some((parent, name)) => parent.join(name),
            None => path,
        };
        let Some(name) = resolved.file_name() else {
            return resolved;
        };
        let folded_name = name.to_string_lossy().to_uppercase();
        let folded_path = PathBuf::from(resolved.to_string_lossy().to_uppercase());

        self.tabs
            .iter()
            .filter_map(|tab| tab.file_path.as_deref())
            .chain(self.workspace.files.iter().map(|file| file.path.as_path()))
            .find(|candidate| {
                if *candidate == resolved {
                    return true;
                }
                let Some(candidate_name) = candidate.file_name() else {
                    return false;
                };
                // Limit filesystem checks to paths with plausible spellings.
                if !candidate_name
                    .to_string_lossy()
                    .chars()
                    .flat_map(char::to_uppercase)
                    .eq(folded_name.chars())
                {
                    return false;
                }
                if Path::new(&candidate.to_string_lossy().to_uppercase()) == folded_path {
                    return same_file::is_same_file(candidate, &resolved).unwrap_or(false);
                }

                // A tab can use a symlink for the directory resolved by `..`.
                // Keep explicitly opened network tabs out of this lookup.
                #[cfg(windows)]
                if let Some(std::path::Component::Prefix(prefix)) = candidate.components().next() {
                    use std::path::Prefix;
                    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
                        return false;
                    }
                }
                canonical_parent.as_ref().is_some_and(|parent| {
                    candidate
                        .parent()
                        .and_then(|dir| dunce::canonicalize(dir).ok())
                        .as_ref()
                        == Some(parent)
                        && (candidate_name == name
                            || same_file::is_same_file(candidate, &resolved).unwrap_or(false))
                })
            })
            .map_or(resolved, Path::to_path_buf)
    }

    /// Put the caret on the heading `#fragment` names in the active note.
    pub(super) fn jump_to_anchor(&mut self, fragment: &str, cx: &mut Context<Self>) {
        let headings = self.outline_headings();
        let is_raw = self.effective_view_mode() == ViewMode::Raw;
        let found = self.active_tab().and_then(|tab| {
            let parsed = if is_raw { None } else { tab.cached_parse() };
            find_heading_anchor_in(&headings, &tab.content, parsed, fragment)
        });
        match found {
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
            index.content.push_str("unsaved\n");
            index.is_modified = true;
            app.follow_link("sub/meeting.md", cx);
            let tabs = app.tabs.len();

            app.follow_link("../index.md", cx);
            assert_eq!(app.tabs.len(), tabs, "no duplicate tab");
            assert_eq!(app.active_tab_id, index_id);
            assert!(app.active_tab().unwrap().content.ends_with("unsaved\n"));
        });
    }

    #[std_test]
    fn case_variant_links_follow_the_filesystem_and_keep_open_edits() {
        let fixture = Fixture::new("case");
        let original = fixture.root.join("sub").join("r\u{e9}sum\u{e9}.md");
        let variant = fixture.root.join("SUB").join("R\u{c9}SUM\u{c9}.md");
        std::fs::write(&original, "# Original\n").unwrap();
        let is_alias = variant.is_file();
        if !is_alias {
            std::fs::create_dir_all(variant.parent().unwrap()).unwrap();
            std::fs::write(&variant, "# Distinct\n").unwrap();
        }

        let mut cx = TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
        view.update(cx, |app, cx| {
            open_index(app, &fixture.root);
            let index_id = app.active_tab_id.clone();
            app.workspace.files.push(WorkspaceFile {
                id: "original".into(),
                name: "r\u{e9}sum\u{e9}.md".into(),
                path: original.clone(),
                folder_id: None,
                file_type: FileType::Markdown,
            });
            assert_eq!(
                app.resolve_note_link_path(variant.clone()),
                if is_alias {
                    original.clone()
                } else {
                    variant.clone()
                }
            );
            app.workspace.files.clear();

            app.follow_link("sub/r\u{e9}sum\u{e9}.md", cx);
            let original_id = app.active_tab_id.clone();
            let tab = app.active_tab_mut().unwrap();
            tab.content.push_str("unsaved\n");
            tab.is_modified = true;
            app.activate_tab(index_id);
            let tabs = app.tabs.len();

            app.follow_link("SUB/R\u{c9}SUM\u{c9}.md", cx);
            let tab = app.active_tab().unwrap();
            assert!(app.error_message.is_none());
            if is_alias {
                assert_eq!(app.tabs.len(), tabs);
                assert_eq!(app.active_tab_id, original_id);
                assert_eq!(tab.file_path.as_deref(), Some(original.as_path()));
                assert!(tab.content.ends_with("unsaved\n"));
            } else {
                assert_eq!(app.tabs.len(), tabs + 1);
                assert_eq!(tab.file_path.as_deref(), Some(variant.as_path()));
                assert_eq!(tab.content, "# Distinct\n");
            }
        });
    }

    #[std_test]
    fn queued_case_variant_links_reuse_a_tab_opened_while_waiting() {
        let fixture = Fixture::new("case-queued");
        let original = fixture.root.join("sub").join("meeting.md");
        let variant = fixture.root.join("sub").join("MEETING.md");
        let is_alias = variant.is_file();
        if !is_alias {
            std::fs::write(&variant, "# Distinct\n\n## Decisions\n").unwrap();
        }

        let mut cx = TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
        let before = view.update(cx, |app, cx| {
            open_index(app, &fixture.root);
            app.async_read_bytes = 0;
            let before = app.tabs.len();
            app.follow_link("sub/meeting.md", cx);
            app.follow_link("sub/MEETING.md#decisions", cx);
            assert_eq!(app.tabs.len(), before);
            assert_eq!(app.read_queue.len(), 1);
            before
        });
        cx.run_until_parked();
        view.update(cx, |app, _| {
            let (expected_tabs, expected_path) = if is_alias {
                (before + 1, &original)
            } else {
                (before + 2, &variant)
            };
            assert_eq!(app.tabs.len(), expected_tabs);
            let tab = app.active_tab().unwrap();
            assert_eq!(tab.file_path.as_deref(), Some(expected_path.as_path()));
            let heading = tab.content.find("## Decisions").unwrap();
            assert_eq!(tab.selection_range(), heading..heading);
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
