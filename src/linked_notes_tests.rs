//! Linked notes: the `[[` picker writes a link, the background index finds
//! the notes that link here, and Ctrl+click follows a wiki link.

use super::*;
use crate::model::note_links::Backlink;
use crate::model::settings::LinkStyle;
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
        let root = std::env::temp_dir().join(format!(
            "litemark-linked-notes-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("projects")).unwrap();
        std::fs::write(
            root.join("inbox.md"),
            "Today: see [the plan](projects/beta%20plan.md).\n",
        )
        .unwrap();
        std::fs::write(
            root.join("projects").join("beta plan.md"),
            "No headings here, just text.\n",
        )
        .unwrap();
        std::fs::write(
            root.join("projects").join("notes.md"),
            "# Notes\n\nLinks to [[beta plan#Next steps|the plan]] too.\n",
        )
        .unwrap();
        Self { root }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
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
    view.update(cx, |app, cx| {
        app.workspace = scan_workspace_dir(&fixture.root, true).into();
        app.refresh_workspace_ids();
        app.start_link_index(cx);
    });
    cx.run_until_parked();
    (view, cx)
}

fn open(view: &Entity<LiteMarkApp>, path: PathBuf, cx: &mut gpui::VisualTestContext) {
    view.update(cx, |app, cx| app.open_recent(path, cx));
    cx.run_until_parked();
}

/// Type `text` at the end of the active note with the caret after it.
fn type_at_end(app: &mut LiteMarkApp, text: &str, caret_back: usize) {
    let tab = app.active_tab_mut().unwrap();
    let end = tab.content.len();
    tab.edit(end..end, text);
    tab.caret.move_to(end + text.len() - caret_back);
    tab.refresh_cursor();
}

#[std_test]
fn the_index_lists_the_notes_that_link_here() {
    let fixture = Fixture::new("index");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    open(&view, fixture.path("projects/beta plan.md"), cx);
    view.update(cx, |app, _cx| {
        let back: Vec<Backlink> = app.active_backlinks().to_vec();
        let sources: Vec<_> = back.iter().map(|b| b.source.clone()).collect();
        assert_eq!(
            sources,
            vec![fixture.path("inbox.md"), fixture.path("projects/notes.md")]
        );
        assert_eq!(back[0].snippet, "Today: see the plan.");
        assert_eq!((back[1].line, back[1].col), (2, 9));
        // No headings, but notes link here: the card still shows.
        assert!(app.outline_visible());
    });
}

#[std_test]
fn the_index_reads_links_in_a_big_note() {
    let fixture = Fixture::new("big");
    let text = "plain words in a long note\n".repeat(200_000) + "See [[beta plan]].\n";
    assert!(text.len() as u64 > crate::services::fs_service::SCAN_TOGETHER_BYTES);
    std::fs::write(fixture.path("big.md"), text).unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    open(&view, fixture.path("projects/beta plan.md"), cx);
    view.read_with(cx, |app, _cx| {
        let big = fixture.path("big.md");
        let link = app.active_backlinks().iter().find(|b| b.source == big);
        assert_eq!(link.map(|b| (b.line, b.col)), Some((200_000, 4)));
    });
}

#[std_test]
fn a_saved_link_shows_up_after_the_next_build() {
    let fixture = Fixture::new("save");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    let alpha = fixture.path("alpha.md");
    std::fs::write(&alpha, "[[notes]]\n").unwrap();
    view.update(cx, |app, cx| {
        app.links.note_saved(&alpha);
        app.workspace = scan_workspace_dir(&fixture.root, true).into();
        app.refresh_workspace_ids();
        app.start_link_index(cx);
    });
    cx.run_until_parked();
    open(&view, fixture.path("projects/notes.md"), cx);
    view.update(cx, |app, _cx| {
        assert!(app.links.is_idle());
        let sources: Vec<_> = app
            .active_backlinks()
            .iter()
            .map(|b| b.source.clone())
            .collect();
        assert_eq!(sources, vec![alpha.clone()]);
    });
}

#[std_test]
fn typing_double_bracket_picks_a_note_and_writes_a_markdown_link() {
    let fixture = Fixture::new("picker");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    open(&view, fixture.path("inbox.md"), cx);
    view.update(cx, |app, cx| {
        type_at_end(app, "Next: [[]]", 2);
        app.maybe_start_note_link(cx);
        let picker = app.quick_open.as_ref().expect("the picker opens");
        assert!(picker.link.is_some());
        // Other workspace notes are offered even with no other recent notes,
        // and the note itself isn't offered.
        assert_eq!(picker.notes.len(), 2);
        assert!(picker
            .notes
            .iter()
            .all(|hit| hit.path != fixture.path("inbox.md")));

        app.quick_open_query_changed("bplan".into(), cx);
        app.quick_open_activate(None, cx);
        assert!(app.quick_open.is_none());
        let tab = app.active_tab().unwrap();
        assert!(
            tab.content
                .ends_with("Next: [beta plan](projects/beta%20plan.md)"),
            "{}",
            tab.content
        );
        assert_eq!(tab.caret.range, tab.content.len()..tab.content.len());
    });
}

#[std_test]
fn link_picker_lists_workspace_notes_when_recents_empty_and_puts_recents_first() {
    let fixture = Fixture::new("picker-recents");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    open(&view, fixture.path("inbox.md"), cx);
    view.update(cx, |app, cx| {
        // Clear recent_notes completely: workspace's other notes must still appear.
        app.settings.recent_notes.clear();
        type_at_end(app, "[[]]", 2);
        app.maybe_start_note_link(cx);
        let picker = app.quick_open.as_ref().expect("the picker opens");
        let paths: Vec<_> = picker.notes.iter().map(|hit| hit.path.clone()).collect();
        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&fixture.path("projects/beta plan.md")));
        assert!(paths.contains(&fixture.path("projects/notes.md")));
        assert!(!paths.contains(&fixture.path("inbox.md")));
        assert_eq!(picker.selected, 0);
        app.close_quick_open(cx);

        // When recent_notes has one other workspace note (plus own and an outside
        // path), the matching recent appears first followed by remaining notes
        // without duplicates.
        app.settings.recent_notes = vec![
            fixture.path("inbox.md"),
            fixture.path("nonexistent.md"),
            fixture.path("projects/notes.md"),
            fixture.path("projects/notes.md"),
        ];
        app.maybe_start_note_link(cx);
        let picker = app.quick_open.as_ref().expect("the picker opens");
        let paths: Vec<_> = picker.notes.iter().map(|hit| hit.path.clone()).collect();
        assert_eq!(
            paths,
            vec![
                fixture.path("projects/notes.md"),
                fixture.path("projects/beta plan.md"),
            ]
        );
        assert_eq!(picker.selected, 0);
    });
}

#[std_test]
fn tab_switches_the_picker_to_wiki_links() {
    let fixture = Fixture::new("wiki");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    open(&view, fixture.path("projects/notes.md"), cx);
    view.update(cx, |app, cx| {
        type_at_end(app, "[[", 0);
        app.maybe_start_note_link(cx);
        app.quick_open_switch_mode(cx);
        assert_eq!(app.settings.link_style, LinkStyle::Wiki);
        app.quick_open_query_changed("inbox".into(), cx);
        app.quick_open_activate(None, cx);
        let tab = app.active_tab().unwrap();
        assert!(tab.content.ends_with("[[inbox]]"), "{}", tab.content);
    });
}

#[std_test]
fn an_edit_while_the_picker_is_open_cancels_the_link() {
    let fixture = Fixture::new("stale");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    open(&view, fixture.path("inbox.md"), cx);
    view.update(cx, |app, cx| {
        type_at_end(app, "[[]]", 2);
        app.maybe_start_note_link(cx);
        type_at_end(app, "x", 0);
        let before = app.active_tab().unwrap().content.clone();
        app.quick_open_activate(None, cx);
        assert_eq!(app.active_tab().unwrap().content, before);
    });
}

#[std_test]
fn the_picker_gives_the_keys_back_on_a_closing_bracket_or_no_match() {
    let fixture = Fixture::new("handback");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    open(&view, fixture.path("inbox.md"), cx);
    // `[[1, 2], [3, 4]]` in prose: the `]` closes the picker, and what was
    // typed in it lands in the note with the caret after it.
    view.update(cx, |app, cx| {
        type_at_end(app, "m = [[]]", 2);
        app.maybe_start_note_link(cx);
        assert!(app.quick_open.is_some());
        app.quick_open_query_changed("1, 2]".into(), cx);
    });
    cx.run_until_parked();
    view.update(cx, |app, cx| {
        assert!(app.quick_open.is_none(), "the picker stayed open");
        assert_eq!(app.field_focus, TextInput::Editor);
        let tab = app.active_tab().unwrap();
        assert!(tab.content.ends_with("m = [[1, 2]]"), "{}", tab.content);
        let caret = tab.content.len() - 1;
        assert_eq!(tab.caret.range, caret..caret);

        // A query no note matches gives the keys back too.
        type_at_end(app, "\nsee [[]]", 2);
        app.maybe_start_note_link(cx);
        assert!(app.quick_open.is_some());
        app.quick_open_query_changed("zzqx".into(), cx);
    });
    cx.run_until_parked();
    view.update(cx, |app, _cx| {
        assert!(app.quick_open.is_none(), "the picker stayed open");
        let tab = app.active_tab().unwrap();
        assert!(tab.content.ends_with("see [[zzqx]]"), "{}", tab.content);
        let caret = tab.content.len() - 2;
        assert_eq!(tab.caret.range, caret..caret);
    });
}

#[std_test]
fn a_link_picked_in_an_untitled_note_still_works_once_saved_in_a_subfolder() {
    let fixture = Fixture::new("untitled");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    view.update(cx, |app, cx| {
        app.handle_new_tab();
        let id = app.active_tab_id.clone();
        assert!(app.active_tab().unwrap().file_path.is_none());
        type_at_end(app, "See [[]]", 2);
        app.maybe_start_note_link(cx);
        app.quick_open_query_changed("bplan".into(), cx);
        app.quick_open_activate(None, cx);
        assert_eq!(
            app.active_tab().unwrap().content,
            "See [beta plan](projects/beta%20plan.md)"
        );

        // Save As into `projects/`: what is written, and the note after it,
        // link from there.
        let new_path = fixture.path("projects/today.md");
        let relinks = app.relinks_for_save(&id, &new_path);
        assert_eq!(
            app.file_text_with(&id, &relinks),
            "See [beta plan](beta%20plan.md)"
        );
        app.take_relinks(&id, &relinks);
        let tab = app.active_tab().unwrap();
        assert_eq!(tab.content, "See [beta plan](beta%20plan.md)");
        assert_eq!(tab.caret.range.end, tab.content.len());
    });
    // A note with a name keeps its links as written.
    open(&view, fixture.path("inbox.md"), cx);
    view.update(cx, |app, _cx| {
        let id = app.active_tab_id.clone();
        assert!(app
            .relinks_for_save(&id, &fixture.path("projects/copy.md"))
            .is_empty());
    });
}

#[std_test]
fn brackets_in_code_do_not_open_the_picker() {
    let fixture = Fixture::new("code");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    open(&view, fixture.path("inbox.md"), cx);
    view.update(cx, |app, cx| {
        type_at_end(app, "\n```\nlet a = b[[]]", 2);
        app.maybe_start_note_link(cx);
        assert!(app.quick_open.is_none());
    });
}

#[std_test]
fn ctrl_click_on_a_wiki_link_opens_the_note() {
    let fixture = Fixture::new("follow");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    open(&view, fixture.path("projects/notes.md"), cx);
    view.update(cx, |app, cx| {
        let content = app.active_tab().unwrap().content.clone();
        // Plain text is not a link: nothing happens.
        assert!(!app.follow_wiki_link_at(content.find("Notes").unwrap(), cx));
        assert!(app.follow_wiki_link_at(content.find("the plan").unwrap(), cx));
    });
    cx.run_until_parked();
    view.update(cx, |app, _cx| {
        assert_eq!(
            app.active_tab().unwrap().file_path.as_deref(),
            Some(fixture.path("projects/beta plan.md").as_path())
        );
    });
}

#[std_test]
fn wiki_links_resolve_on_a_plain_start_before_any_rescan() {
    // Startup with no reopened tabs and no drafts: the workspace is scanned
    // but nothing calls `refresh_workspace_ids`, only the first index build.
    let fixture = Fixture::new("plain-start");
    let mut cx = TestAppContext::single();
    let (view, cx) = cx.add_window_view(|_window, cx| LiteMarkApp::test_new("", cx));
    view.update(cx, |app, cx| {
        app.workspace = scan_workspace_dir(&fixture.root, true).into();
        // As `new()` leaves it: the workspace scanned, the link state fresh,
        // so the first frame's build is the only thing that runs.
        app.links = Default::default();
        app.start_link_index(cx);
    });
    cx.run_until_parked();
    open(&view, fixture.path("projects/notes.md"), cx);
    view.update(cx, |app, cx| {
        let content = app.active_tab().unwrap().content.clone();
        assert!(app.follow_wiki_link_at(content.find("the plan").unwrap(), cx));
    });
    cx.run_until_parked();
    view.update(cx, |app, _cx| {
        assert_eq!(
            app.active_tab().unwrap().file_path.as_deref(),
            Some(fixture.path("projects/beta plan.md").as_path())
        );
    });
}

#[std_test]
fn follow_wiki_link_ignores_code_blocks_inline_code_and_frontmatter() {
    let fixture = Fixture::new("follow-ignore");
    let doc = concat!(
        "---\n",
        "related: [[beta plan]]\n",
        "---\n\n",
        "Inline `[[beta plan]]` code.\n\n",
        "```\n",
        "[[beta plan]]\n",
        "```\n\n",
        "    [[beta plan]]\n\n",
        "Real: [[[beta plan]]] and \\\\[[beta plan]]\n",
    );
    std::fs::write(fixture.path("projects/notes.md"), doc).unwrap();
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    open(&view, fixture.path("projects/notes.md"), cx);
    view.update(cx, |app, cx| {
        let content = app.active_tab().unwrap().content.clone();
        let positions: Vec<usize> = content.match_indices("beta plan").map(|(i, _)| i).collect();
        assert_eq!(positions.len(), 6);
        // Frontmatter, inline code, fenced code, indented code are all ignored.
        assert!(!app.follow_wiki_link_at(positions[0], cx), "frontmatter");
        assert!(!app.follow_wiki_link_at(positions[1], cx), "inline code");
        assert!(!app.follow_wiki_link_at(positions[2], cx), "fenced code");
        assert!(!app.follow_wiki_link_at(positions[3], cx), "indented code");
        // Real wiki links with triple brackets work.
        assert!(app.follow_wiki_link_at(positions[4], cx), "triple bracket");
        assert_eq!(
            app.active_tab().unwrap().file_path.as_deref(),
            Some(fixture.path("projects/beta plan.md").as_path())
        );
    });
    open(&view, fixture.path("projects/notes.md"), cx);
    view.update(cx, |app, cx| {
        let content = app.active_tab().unwrap().content.clone();
        let positions: Vec<usize> = content.match_indices("beta plan").map(|(i, _)| i).collect();
        // Real wiki links with even preceding backslashes work.
        assert!(app.follow_wiki_link_at(positions[5], cx), "even backslash");
        assert_eq!(
            app.active_tab().unwrap().file_path.as_deref(),
            Some(fixture.path("projects/beta plan.md").as_path())
        );
    });
}

#[std_test]
fn the_card_draws_the_linked_from_list() {
    let fixture = Fixture::new("render");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    open(&view, fixture.path("projects/beta plan.md"), cx);
    view.update(cx, |app, cx| {
        app.outline_open = true;
        cx.notify();
    });
    cx.run_until_parked();
    // Drawing the card with its backlinks must not panic, and keeps it open.
    view.update(cx, |app, _cx| {
        assert!(app.outline_expanded());
        assert_eq!(app.active_backlinks().len(), 2);
    });
}

#[std_test]
fn save_on_close_updates_backlinks() {
    let fixture = Fixture::new("review-save-close");
    let mut cx = TestAppContext::single();
    let (view, cx) = app_in(&fixture, &mut cx);
    let target = fixture.path("projects/notes.md");
    let source = fixture.path("inbox.md");
    open(&view, target.clone(), cx);
    open(&view, source.clone(), cx);
    view.update(cx, |app, cx| {
        type_at_end(app, "[[notes]]", 0);
        app.handle_close_tab(app.active_tab_id.clone());
        app.answer_prompt("Save", cx);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(std::fs::read_to_string(&source)
        .unwrap()
        .contains("[[notes]]"));
    open(&view, target, cx);
    view.update(cx, |app, _| {
        assert!(app.active_backlinks().iter().any(|b| b.source == source));
    });
}
