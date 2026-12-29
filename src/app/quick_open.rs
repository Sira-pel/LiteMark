//! The Ctrl+P quick-open pop-up: find a note by name, or a line inside notes.

use super::*;
use crate::model::quick_open::*;
use crate::services::fs_service::{read_note_to_scan, ScannedNote, SCAN_TOGETHER_BYTES};
use std::collections::HashMap;
use std::sync::atomic::Ordering;

/// Wait this long after the last keystroke before searching note contents.
const CONTENT_SEARCH_DEBOUNCE_MS: u64 = 150;

/// What the pop-up shows while it is open.
pub(crate) struct QuickOpen {
    pub mode: QuickMode,
    pub query: String,
    pub selected: usize,
    pub notes: Vec<NoteHit>,
    pub contents: Vec<ContentHit>,
    /// A content search is waiting or running for the current query.
    pub searching: bool,
    pub scroll: ScrollHandle,
    /// Recent notes that still exist, checked on disk once per opening
    /// rather than on every keystroke.
    pub recents: Option<Vec<PathBuf>>,
    /// Set when `[[` opened the pop-up: Enter writes a link to the picked
    /// note there instead of opening it.
    pub link: Option<super::link_index::LinkInsert>,
}

impl QuickOpen {
    pub fn len(&self) -> usize {
        match self.mode {
            QuickMode::Notes => self.notes.len(),
            QuickMode::Contents => self.contents.len(),
        }
    }
}

impl LiteMarkApp {
    /// Ctrl+P and Ctrl+Shift+F. When the pop-up is already open this only
    /// switches its mode.
    pub(crate) fn open_quick_open(&mut self, mode: QuickMode, cx: &mut Context<Self>) {
        if let Some(open) = self.quick_open.as_mut() {
            // Ctrl+P in the `[[` picker turns it into the plain pop-up.
            open.link = None;
            open.mode = mode;
            open.selected = 0;
            self.refresh_quick_open(cx);
            return;
        }
        // Another pop-up is up (a prompt, Help): leave it be.
        if self.modal_choice_count() > 0 {
            return;
        }
        self.open_menu = None;
        self.menu_selected_ix = None;
        self.menu_open_submenu_ix = None;
        self.editor_context_menu = None;
        self.workspace_menu_open = false;
        self.sidebar_menu = None;
        self.sidebar_keyboard = false;
        self.quick_open_field
            .update(cx, |field, _cx| field.set_text(""));
        self.quick_open = Some(QuickOpen {
            mode,
            query: String::new(),
            selected: 0,
            notes: Vec::new(),
            contents: Vec::new(),
            searching: false,
            scroll: ScrollHandle::new(),
            recents: None,
            link: None,
        });
        self.field_focus = TextInput::QuickOpen;
        self.field_owns_keys = true;
        self.applied_focus = None;
        self.refresh_quick_open(cx);
    }

    pub(crate) fn close_quick_open(&mut self, cx: &mut Context<Self>) {
        if self.quick_open.take().is_none() {
            return;
        }
        // Whatever search is still running is stale now.
        self.quick_open_epoch.fetch_add(1, Ordering::SeqCst);
        // The copies of big unsaved notes only serve searches typed in a row.
        self.search_text_cache = HashMap::new();
        self.quick_open_field
            .update(cx, |field, _cx| field.set_text(""));
        self.field_focus = TextInput::Editor;
        self.field_owns_keys = false;
        self.applied_focus = None;
    }

    pub(crate) fn quick_open_switch_mode(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.quick_open.as_mut() else {
            return;
        };
        // The `[[` picker has no Contents list: Tab picks the link style.
        if open.link.is_some() {
            self.toggle_link_style(cx);
            return;
        }
        open.mode = open.mode.toggled();
        open.selected = 0;
        self.refresh_quick_open(cx);
    }

    pub(crate) fn quick_open_set_mode(&mut self, mode: QuickMode, cx: &mut Context<Self>) {
        if self
            .quick_open
            .as_ref()
            .is_some_and(|open| open.link.is_some())
        {
            return;
        }
        if self
            .quick_open
            .as_ref()
            .is_some_and(|open| open.mode != mode)
        {
            self.quick_open_switch_mode(cx);
        }
    }

    pub(crate) fn quick_open_step(&mut self, down: bool) {
        let Some(open) = self.quick_open.as_mut() else {
            return;
        };
        open.selected = step_wrapping(open.selected, open.len(), down);
        open.scroll.scroll_to_item(open.selected);
    }

    pub(crate) fn quick_open_query_changed(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(open) = self.quick_open.as_mut() else {
            return;
        };
        if open.query == text {
            return;
        }
        open.query = text;
        open.selected = 0;
        self.refresh_quick_open(cx);
        // The `[[` picker gives the keys back to the note once what is typed
        // can't be a note name: a `]` (as in `[[1, 2], [3, 4]]`) or a query
        // that matches no note. The field is mid-update here, and closing the
        // picker clears it: wait until the update is over.
        if self.quick_open.as_ref().is_some_and(|open| {
            open.link.is_some()
                && (open.query.contains(']')
                    || (!open.query.trim().is_empty() && open.notes.is_empty()))
        }) {
            let this = cx.entity().downgrade();
            cx.defer(move |app| {
                this.update(app, |this, cx| this.hand_link_picker_back(cx))
                    .ok();
            });
        }
    }

    /// Recompute the list for the current mode and query. Notes are matched
    /// on the spot from the scanned workspace; contents are searched in the
    /// background after a short pause.
    fn refresh_quick_open(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.quick_open.as_ref() else {
            return;
        };
        if open.link.is_some() {
            self.quick_open_epoch.fetch_add(1, Ordering::SeqCst);
            self.refresh_link_picker(cx);
            return;
        }
        let (mode, query) = (open.mode, open.query.clone());
        match mode {
            QuickMode::Notes => {
                self.quick_open_epoch.fetch_add(1, Ordering::SeqCst);
                let recents = if !query.trim().is_empty() {
                    Vec::new()
                } else if let Some(cached) = open.recents.clone() {
                    cached
                } else {
                    let list = self.recent_notes_for_menu();
                    if let Some(open) = self.quick_open.as_mut() {
                        open.recents = Some(list.clone());
                    }
                    list
                };
                let notes = match_notes_by(
                    &self.workspace.files,
                    |file| file.path.as_path(),
                    &recents,
                    &self.workspace.folder_path,
                    &query,
                    MAX_NOTE_RESULTS,
                );
                if let Some(open) = self.quick_open.as_mut() {
                    open.notes = notes;
                    open.searching = false;
                    open.scroll.scroll_to_item(0);
                }
            }
            QuickMode::Contents => self.start_content_search(query, cx),
        }
        cx.notify();
    }

    fn start_content_search(&mut self, query: String, cx: &mut Context<Self>) {
        let ticket = self.quick_open_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        let epoch = self.quick_open_epoch.clone();
        if query.trim().is_empty() {
            if let Some(open) = self.quick_open.as_mut() {
                open.contents.clear();
                open.searching = false;
            }
            return;
        }
        if let Some(open) = self.quick_open.as_mut() {
            open.contents.clear();
            open.searching = true;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(CONTENT_SEARCH_DEBOUNCE_MS))
                .await;
            if epoch.load(Ordering::SeqCst) != ticket {
                return;
            }
            // Snapshot the file list only for the query that survived the
            // debounce, not on every keystroke.
            let Ok((files, unsaved, root)) = this.update(cx, |this, _| {
                let (files, unsaved) = this.content_search_snapshot();
                (files, unsaved, this.workspace.folder_path.clone())
            }) else {
                return;
            };
            let search_query = query.clone();
            let stale = epoch.clone();
            let hits = cx
                .background_executor()
                .spawn(async move {
                    search_contents(
                        &files,
                        &root,
                        &search_query,
                        |path: &Path| match unsaved.get(path) {
                            Some(text) => Some(SearchText::Unsaved(&text[..])),
                            None => {
                                read_note_to_scan(path, || stale.load(Ordering::SeqCst) != ticket)
                                    .map(SearchText::File)
                            }
                        },
                        || stale.load(Ordering::SeqCst) != ticket,
                        MAX_HITS_PER_NOTE,
                        MAX_CONTENT_HITS,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                // A newer query, or a closed pop-up, makes these stale.
                if epoch.load(Ordering::SeqCst) != ticket {
                    return;
                }
                if let Some(open) = this.quick_open.as_mut() {
                    if open.mode == QuickMode::Contents && open.query == query {
                        open.contents = hits;
                        open.searching = false;
                        open.selected = 0;
                        open.scroll.scroll_to_item(0);
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Enter, or a click on row `ix`.
    pub(crate) fn quick_open_activate(&mut self, ix: Option<usize>, cx: &mut Context<Self>) {
        let Some(open) = self.quick_open.as_ref() else {
            return;
        };
        let ix = ix.unwrap_or(open.selected);
        match open.mode {
            QuickMode::Notes => {
                let Some(path) = open.notes.get(ix).map(|hit| hit.path.clone()) else {
                    return;
                };
                let link = open.link.clone();
                self.close_quick_open(cx);
                match link {
                    Some(link) => self.insert_note_link(link, path, cx),
                    None => self.open_recent(path, cx),
                }
            }
            QuickMode::Contents => {
                let Some(hit) = open.contents.get(ix).cloned() else {
                    return;
                };
                let query = open.query.clone();
                self.close_quick_open(cx);
                self.open_content_hit(hit, query, cx);
            }
        }
        cx.notify();
    }

    /// Open the note, put the caret on the match and load the query into
    /// the find bar, so Enter there steps to the next match.
    pub(crate) fn open_content_hit(
        &mut self,
        hit: ContentHit,
        query: String,
        cx: &mut Context<Self>,
    ) {
        self.open_recent_then(hit.path.clone(), cx, move |this, cx| {
            this.select_content_hit(hit, query, cx);
        });
    }

    fn select_content_hit(&mut self, hit: ContentHit, query: String, cx: &mut Context<Self>) {
        self.find_term = query.clone();
        // The content search ignores case, so the find bar must too, or the
        // hit it found may not be among the find bar's matches.
        self.match_case = false;
        self.find_field
            .update(cx, |field, _cx| field.set_text(query));
        self.show_find_replace = true;
        self.show_replace_row = false;
        self.pending_find_focus = true;
        self.find_index = None;
        self.refresh_find();
        let hits = self.find_hits.clone();
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let line_start = line_start_offset(&tab.content, hit.line);
        let start = (line_start + hit.col).min(tab.content.len());
        let line_end = tab.content[line_start..]
            .find('\n')
            .map_or(tab.content.len(), |i| line_start + i);
        let index = hits
            .iter()
            .position(|range| range.start == start)
            // The tab text can differ from the file (line endings); fall
            // back to the first match on that line, never a later one.
            .or_else(|| {
                hits.iter()
                    .position(|range| range.start >= line_start && range.start < line_end)
            });
        if let Some(index) = index {
            tab.caret.range = hits[index].clone();
            tab.caret.reversed = false;
            tab.caret.preferred_col = None;
            tab.refresh_cursor();
            self.find_index = Some(index);
            self.not_found = false;
            self.scroll_selection_into_view();
        }
    }

    /// Keep workspace order and snapshot a dirty tab only if it will be searched.
    /// The text of a big note is copied once per change and shared with
    /// every search after that, so the UI thread doesn't copy megabytes on
    /// each search.
    pub(super) fn content_search_snapshot(&mut self) -> (Vec<PathBuf>, HashMap<PathBuf, Arc<str>>) {
        let mut cached = std::mem::take(&mut self.search_text_cache);
        let mut kept = HashMap::new();
        let dirty: HashMap<&Path, &DocumentTab> = self
            .tabs
            .iter()
            .filter(|tab| !tab.deferred_load && tab.file_type != FileType::Pdf)
            .filter(|tab| tab.is_modified || self.saves_in_flight.contains(&tab.id))
            .filter_map(|tab| Some((tab.file_path.as_deref()?, tab)))
            .collect();
        let mut unsaved = HashMap::new();
        let files = self
            .workspace
            .files
            .iter()
            .filter(|file| file.file_type != FileType::Pdf)
            .filter_map(|file| {
                if let Some(&tab) = dirty.get(file.path.as_path()) {
                    let text = tab.content.as_str();
                    if text.len() as u64 > MAX_SEARCH_BYTES {
                        return None;
                    }
                    let shared = if text.len() as u64 > SCAN_TOGETHER_BYTES {
                        let shared = match cached.remove(&tab.id) {
                            Some((revision, len, shared))
                                if revision == tab.revision && len == text.len() =>
                            {
                                shared
                            }
                            _ => Arc::from(text),
                        };
                        kept.insert(tab.id.clone(), (tab.revision, text.len(), shared.clone()));
                        shared
                    } else {
                        Arc::from(text)
                    };
                    unsaved.insert(file.path.clone(), shared);
                }
                Some(file.path.clone())
            })
            .collect();
        // Notes that were saved or closed since drop their copies.
        self.search_text_cache = kept;
        (files, unsaved)
    }
}

/// A note's text for the content search: the unsaved text of an open tab, or
/// the file.
enum SearchText<'a> {
    Unsaved(&'a str),
    File(ScannedNote),
}

impl AsRef<str> for SearchText<'_> {
    fn as_ref(&self) -> &str {
        match self {
            Self::Unsaved(text) => text,
            Self::File(note) => note.as_ref(),
        }
    }
}
