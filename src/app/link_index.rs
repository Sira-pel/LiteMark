//! Linked notes in the app: the background link index behind the backlinks
//! list, and the `[[` note picker that writes a link.
//!
//! Speed rule: nothing here runs per keystroke or per frame beyond a flag
//! check. The index is built on the background executor after a workspace
//! scan or a save, and only notes whose size or time changed are read again.

use super::*;
use crate::markdown::{InlineTagKind, LineKind};
use crate::model::note_links::{
    build_link_index_with_names, is_indexed_note, markdown_link_to, normalize_path, wiki_link_to,
    Backlink, LinkIndex, NoteNames,
};
use std::collections::HashSet;
use std::time::Instant;

/// Notes bigger than this are left out of the index (the same cap the
/// content search uses).
const MAX_INDEXED_BYTES: u64 = crate::model::quick_open::MAX_SEARCH_BYTES;

/// The link index and the state of its next build.
pub(crate) struct LinkState {
    pub index: Arc<LinkIndex>,
    /// The workspace's notes as of the last scan, kept in step with the
    /// file list rather than the background build, so following a
    /// `[[link]]` or writing one never resolves against another workspace
    /// or misses a note just created or renamed. Shared with [`LinkIndex`]
    /// via `Arc` so the workspace note table is never stored twice.
    names: Arc<NoteNames>,
    /// Whether `names` already reflects `workspace.files` (set by
    /// `invalidate` or the initial startup build, cleared by `reset`).
    names_ready: bool,
    /// The workspace changed (scan, save): build again at the next frame.
    wanted: bool,
    running: bool,
    /// Notes to read again even if their size and time look unchanged.
    force: HashSet<PathBuf>,
    /// How long the last build took, for the speed check.
    pub last_build: Option<Duration>,
}

impl Default for LinkState {
    fn default() -> Self {
        Self {
            index: Arc::default(),
            names: Arc::default(),
            names_ready: false,
            // Build once at startup.
            wanted: true,
            running: false,
            force: HashSet::new(),
            last_build: None,
        }
    }
}

impl LinkState {
    /// The workspace's files changed: take its notes' names now and
    /// rebuild the backlinks in the background.
    pub fn invalidate(&mut self, files: &[crate::model::WorkspaceFile]) {
        self.names = Arc::new(NoteNames::new(
            files
                .iter()
                .filter(|file| is_indexed_note(file.file_type))
                .map(|file| file.path.as_path()),
        ));
        self.names_ready = true;
        self.wanted = true;
    }

    /// The workspace's notes, for resolving and writing wiki links.
    pub fn names(&self) -> &NoteNames {
        &self.names
    }

    /// Another workspace was opened: the old backlinks don't apply to it.
    pub fn reset(&mut self) {
        self.index = Arc::default();
        self.names = Arc::default();
        self.names_ready = false;
        self.force.clear();
    }

    /// A note was written: read it again at the next build.
    pub fn note_saved(&mut self, path: &Path) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if !is_indexed_note(FileType::from_filename(&name)) {
            return;
        }
        self.force.insert(normalize_path(path));
        self.wanted = true;
    }

    #[cfg(test)]
    pub fn is_idle(&self) -> bool {
        !self.wanted && !self.running
    }
}

/// Where the `[[` picker writes its link: the `[[` (or `[[]]`) just typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinkInsert {
    pub tab_id: String,
    pub range: Range<usize>,
    /// The tab text the range belongs to; any other edit cancels the insert.
    pub revision: u64,
}

impl LiteMarkApp {
    /// Start a background build of the link index when one is wanted and
    /// none is running. Called once per frame; costs a flag check otherwise.
    pub(super) fn start_link_index(&mut self, cx: &mut Context<Self>) {
        if !self.links.wanted || self.links.running {
            return;
        }
        self.links.wanted = false;
        self.links.running = true;
        let folder = self.workspace.folder_path.clone();
        let notes: Vec<PathBuf> = self
            .workspace
            .files
            .iter()
            .filter(|file| is_indexed_note(file.file_type))
            .map(|file| file.path.clone())
            .collect();
        // Take the names here only when `invalidate` hasn't already built them
        // (e.g. first build at startup before any rescan), so saving a note
        // doesn't stall the UI thread rebuilding the entire note table.
        if !self.links.names_ready {
            self.links.names = Arc::new(NoteNames::new(notes.iter().map(PathBuf::as_path)));
            self.links.names_ready = true;
        }
        let names = Arc::clone(&self.links.names);
        let previous = self.links.index.clone();
        if notes.is_empty() && previous.sources.is_empty() {
            self.links.running = false;
            return;
        }
        let force = std::mem::take(&mut self.links.force);
        cx.spawn(async move |this, cx| {
            let started = Instant::now();
            let index = cx
                .background_executor()
                .spawn(async move {
                    build_link_index_with_names(&notes, &previous, names, &force, |path| {
                        crate::services::fs_service::read_note_with_limit(path, MAX_INDEXED_BYTES)
                            .ok()
                    })
                })
                .await;
            let took = started.elapsed();
            this.update(cx, |this, cx| {
                this.links.running = false;
                // A build for a workspace that was switched away from is
                // dropped; the switch already asked for a new one.
                if this.workspace.folder_path == folder {
                    let before = this.active_backlinks().to_vec();
                    this.links.index = index;
                    this.links.last_build = Some(took);
                    // Redraw only when the backlinks on screen changed.
                    if this.active_backlinks() != before.as_slice() {
                        cx.notify();
                    }
                }
                if this.links.wanted {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Notes that link to the active note, from the last index build.
    pub(super) fn active_backlinks(&self) -> &[Backlink] {
        let Some(path) = self
            .active_tab()
            .filter(|tab| tab.file_type.supports_markdown_features())
            .and_then(|tab| tab.file_path.as_deref())
        else {
            return &[];
        };
        self.links.index.backlinks(path)
    }

    /// Open the note a backlink comes from, with the caret on the link.
    pub(super) fn open_backlink(&mut self, link: Backlink, cx: &mut Context<Self>) {
        self.outline_open = false;
        self.open_recent_then(link.source.clone(), cx, move |this, _cx| {
            let Some(tab) = this.active_tab_mut() else {
                return;
            };
            let line_start =
                crate::model::quick_open::line_start_offset(&tab.content, link.line as usize + 1);
            // The line may have got shorter since the index read it: stay
            // on it rather than run into the next one.
            let rest = &tab.content[line_start..];
            let line_end = line_start
                + rest
                    .find('\n')
                    .map_or(rest.len(), |i| i - usize::from(rest[..i].ends_with('\r')));
            let mut offset = (line_start + link.col as usize).min(line_end);
            while !tab.content.is_char_boundary(offset) {
                offset -= 1;
            }
            tab.place(offset, false);
            this.field_focus = TextInput::Editor;
            this.field_owns_keys = false;
            this.applied_focus = None;
            this.scroll_caret_to_top();
        });
    }

    /// After a `[` was typed: if it made `[[` in a Markdown note, open the
    /// note picker to write a link there.
    pub(super) fn maybe_start_note_link(&mut self, cx: &mut Context<Self>) {
        if self.quick_open.is_some() || self.modal_choice_count() > 0 {
            return;
        }
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if !tab.file_type.supports_markdown_features() || tab.is_read_only() {
            return;
        }
        let Some(range) = note_link_trigger(&tab.content, tab.caret.range.clone()) else {
            return;
        };
        // Not inside code, where `[[` is just text.
        let in_code = {
            let parsed = tab.parsed();
            parsed
                .resolve_line_at_offset(range.start, &tab.content)
                .is_some_and(|line| {
                    matches!(
                        line.kind(),
                        LineKind::CodeFence { .. }
                            | LineKind::CodeLine
                            | LineKind::Frontmatter { .. }
                    ) || line.inline_pairs().any(|p| {
                        p.kind == InlineTagKind::Code
                            && range.start >= p.inner.start
                            && range.start <= p.inner.end
                    })
                })
        };
        if in_code {
            return;
        }
        let insert = LinkInsert {
            tab_id: tab.id.clone(),
            range,
            revision: tab.revision,
        };
        self.open_quick_open(QuickMode::Notes, cx);
        if let Some(open) = self.quick_open.as_mut() {
            open.link = Some(insert);
        }
        self.refresh_link_picker(cx);
    }

    /// Closes the `[[` picker and writes what was typed in it into the note
    /// after the `[[`, as if it had been typed there, with the caret after
    /// it, so `[[` in plain text costs nothing.
    pub(super) fn hand_link_picker_back(&mut self, cx: &mut Context<Self>) {
        let Some((link, query)) = self
            .quick_open
            .as_mut()
            .and_then(|open| Some((open.link.take()?, std::mem::take(&mut open.query))))
        else {
            return;
        };
        self.close_quick_open(cx);
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == link.tab_id) else {
            return;
        };
        // The note changed since `[[` was typed: leave it as it is.
        let Some(old) = tab.content.get(link.range.clone()) else {
            return;
        };
        if tab.revision != link.revision || !old.starts_with("[[") {
            return;
        }
        let (text, caret) = typed_after_brackets(&old[2..], &query);
        tab.edit(link.range.clone(), &text);
        tab.caret.move_to(link.range.start + caret);
        tab.refresh_cursor();
        self.active_tab_id = link.tab_id;
        self.refresh_find();
        self.scroll_selection_into_view();
        cx.notify();
    }

    /// The `[[` picker lists Markdown notes only, without the note itself.
    pub(super) fn refresh_link_picker(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.quick_open.as_mut() else {
            return;
        };
        let Some(link) = open.link.as_ref() else {
            return;
        };
        let own = self
            .tabs
            .iter()
            .find(|tab| tab.id == link.tab_id)
            .and_then(|tab| tab.file_path.clone());
        // References only: no file record is copied per keystroke.
        let notes: Vec<&WorkspaceFile> = self
            .workspace
            .files
            .iter()
            .filter(|file| is_indexed_note(file.file_type))
            .filter(|file| own.as_deref() != Some(file.path.as_path()))
            .collect();
        let limit = crate::model::quick_open::MAX_NOTE_RESULTS;
        let recents: Vec<PathBuf> = if open.query.trim().is_empty() {
            let note_paths: HashSet<&Path> = notes.iter().map(|file| file.path.as_path()).collect();
            let mut seen: HashSet<&Path> = HashSet::new();
            let mut ordered: Vec<PathBuf> = Vec::with_capacity(notes.len().min(limit));
            for path in &self.settings.recent_notes {
                if ordered.len() >= limit {
                    break;
                }
                let p = path.as_path();
                if note_paths.contains(p) && seen.insert(p) {
                    ordered.push(path.clone());
                }
            }
            for file in &notes {
                if ordered.len() >= limit {
                    break;
                }
                if seen.insert(file.path.as_path()) {
                    ordered.push(file.path.clone());
                }
            }
            ordered
        } else {
            Vec::new()
        };
        open.notes = crate::model::quick_open::match_notes_by(
            &notes,
            |file| file.path.as_path(),
            &recents,
            &self.workspace.folder_path,
            &open.query,
            limit,
        );
        open.selected = 0;
        open.searching = false;
        open.scroll.scroll_to_item(0);
        cx.notify();
    }

    /// Tab in the `[[` picker: switch between Markdown and wiki links.
    pub(super) fn toggle_link_style(&mut self, cx: &mut Context<Self>) {
        self.set_link_style(
            match self.settings.link_style {
                LinkStyle::Markdown => LinkStyle::Wiki,
                LinkStyle::Wiki => LinkStyle::Markdown,
            },
            cx,
        );
    }

    pub(super) fn set_link_style(&mut self, style: LinkStyle, cx: &mut Context<Self>) {
        if self.settings.link_style != style {
            self.settings.link_style = style;
            self.save_settings();
        }
        cx.notify();
    }

    /// The link text the `[[` picker writes for `target` into the note of
    /// `link`, in the style the settings ask for.
    pub(super) fn note_link_text(&self, link: &LinkInsert, target: &Path) -> Option<String> {
        let root = &self.workspace.folder_path;
        let tab = self.tabs.iter().find(|tab| tab.id == link.tab_id)?;
        let source = tab
            .file_path
            .clone()
            .unwrap_or_else(|| root.join("untitled.md"));
        let wiki = match self.settings.link_style {
            LinkStyle::Wiki => wiki_link_to(&source, target, root, self.links.names()),
            LinkStyle::Markdown => None,
        };
        Some(wiki.unwrap_or_else(|| markdown_link_to(source.parent().unwrap_or(root), target)))
    }

    /// Enter or a click in the `[[` picker: replace the `[[` with a link to
    /// `target`.
    pub(super) fn insert_note_link(
        &mut self,
        link: LinkInsert,
        target: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = self.note_link_text(&link, &target) else {
            return;
        };
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == link.tab_id) else {
            return;
        };
        // The note changed since `[[` was typed: leave it as it is.
        if tab.revision != link.revision
            || tab
                .content
                .get(link.range.clone())
                .is_none_or(|text| !text.starts_with("[["))
        {
            return;
        }
        tab.edit(link.range.clone(), &text);
        tab.caret.move_to(link.range.start + text.len());
        tab.refresh_cursor();
        self.active_tab_id = link.tab_id;
        self.refresh_find();
        self.scroll_selection_into_view();
        cx.notify();
    }
}

/// `[[` with `typed` typed after it, before `closing` (the `]]` that
/// auto-pairing added, or nothing): a typed `]` steps over a closing one, as
/// the editor's typing does. Returns the text and the caret offset in it.
fn typed_after_brackets(closing: &str, typed: &str) -> (String, usize) {
    let mut text = String::with_capacity(2 + typed.len() + closing.len());
    text.push_str("[[");
    let mut closing = closing;
    for ch in typed.chars() {
        text.push(ch);
        if ch == ']' {
            if let Some(rest) = closing.strip_prefix(']') {
                closing = rest;
            }
        }
    }
    let caret = text.len();
    text.push_str(closing);
    (text, caret)
}

/// The `[[` before an empty caret, with the `]]` the auto-pairing added
/// after it: the range a picked link replaces. `None` for `[[[`, an
/// escaped `\[[` or a selection.
pub(crate) fn note_link_trigger(content: &str, caret: Range<usize>) -> Option<Range<usize>> {
    if !caret.is_empty() || caret.start > content.len() || !content.is_char_boundary(caret.start) {
        return None;
    }
    let at = caret.start;
    let before = &content[..at];
    if !before.ends_with("[[")
        || before.ends_with("[[[")
        || crate::model::note_links::is_escaped_at(before.as_bytes(), at - 2)
    {
        return None;
    }
    let end = if content[at..].starts_with("]]") {
        at + 2
    } else {
        at
    };
    Some(at - 2..end)
}

#[cfg(test)]
mod tests {
    use super::{note_link_trigger, typed_after_brackets};

    #[test]
    fn typing_after_the_brackets_steps_over_the_paired_closers() {
        assert_eq!(typed_after_brackets("]]", "ab"), ("[[ab]]".into(), 4));
        assert_eq!(typed_after_brackets("]]", "1, 2]"), ("[[1, 2]]".into(), 7));
        assert_eq!(typed_after_brackets("]]", "a]]"), ("[[a]]".into(), 5));
        assert_eq!(typed_after_brackets("]]", "a]]]"), ("[[a]]]".into(), 6));
        assert_eq!(typed_after_brackets("", "x]"), ("[[x]".into(), 4));
    }

    #[test]
    fn trigger_takes_the_auto_paired_brackets() {
        assert_eq!(note_link_trigger("see [[]]", 6..6), Some(4..8));
        assert_eq!(note_link_trigger("see [[", 6..6), Some(4..6));
    }

    #[test]
    fn trigger_skips_triple_escaped_and_selections() {
        assert_eq!(note_link_trigger("[[[]]]", 3..3), None);
        assert_eq!(note_link_trigger("\\[[]]", 3..3), None);
        assert_eq!(note_link_trigger("\\\\\\[[]]", 5..5), None);
        assert_eq!(note_link_trigger("[[x]]", 2..3), None);
        assert_eq!(note_link_trigger("[x", 2..2), None);
    }

    #[test]
    fn trigger_allows_even_preceding_backslashes() {
        assert_eq!(note_link_trigger("\\\\[[", 4..4), Some(2..4));
        assert_eq!(note_link_trigger("\\\\[[]]", 4..4), Some(2..6));
        assert_eq!(note_link_trigger("\\\\\\\\[[", 6..6), Some(4..6));
    }
}
