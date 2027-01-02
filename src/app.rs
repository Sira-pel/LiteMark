use crate::actions::*;
use crate::editor_input::{
    dispatch_editor_input, swallow_table_drag_input, DispatchOutcome, EditorInput,
};
use crate::markdown::{empty_parsed_document, export_stem, render_export, TableColumnAlign};
use crate::model::clipboard::{clipboard_http_url, clipboard_image, clipboard_item, paste_text};
use crate::model::table_ops::TableOp;
use crate::model::text_ops::{range_from_utf16, TAB_DISPLAY_COLUMNS};
use crate::model::*;
use crate::services::*;
use crate::theme::{sz, Theme, ThemeMode};
use crate::ui::table_chrome::{
    action_anchor, clear_drag_for_key, clear_drag_for_modifier, commit_drag_release,
    drag_gap_if_inside, hit_test_occupied, hover_from_hit, next_align, occupied_content,
    retarget_hover, update_drag_gap, TableDrag, TableDragKind, TableHitKind, TableHot,
};
use crate::ui::MenuItem;
use crate::ui::*;
use gpui::prelude::*;
use gpui::*;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

mod commands;
mod drafts;
mod drag_drop;
mod editor_events;
mod file_ops;
mod find;
mod input_handler;
mod key_bindings;
mod link_index;
mod menus;
mod note_assets;
mod note_links;
mod outline;
mod quick_open;
mod render;
mod scroll;
mod sidebar;
mod sidebar_clipboard;
mod speed_test;
mod tabs;

pub(crate) use quick_open::QuickOpen;

/// An item action stored in a menu: run with the window and app.
pub(crate) type MenuAction = Arc<dyn Fn(&mut Window, &mut App) + 'static>;

/// Tabs closed optimistically during a trash, kept so they can be restored
/// in place if the trash fails.
pub(crate) struct OptimisticClose {
    tabs: Vec<(usize, DocumentTab)>,
    prev_active: String,
    placeholder_id: Option<String>,
    prev_selected: Option<SidebarTarget>,
}

/// Result of moving or copying one dropped row.
enum DropOutcome {
    /// Carries the single-item toast text.
    Done(String),
    /// Nothing to do (already in that folder, dropped on itself).
    Skipped,
    Failed(String),
}

/// Shared state for one bulk trash: the result counter and the selection to
/// put back (once, after the last row finishes) if anything failed.
struct BulkTrash {
    report: RefCell<BulkTrashReport>,
    prev_selected: Option<SidebarTarget>,
}

type BulkReport = Rc<BulkTrash>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiSelection {
    pub anchor: SidebarTarget,
    pub cursor: SidebarTarget,
    pub items: Vec<SidebarTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Prompt {
    CloseTab {
        id: String,
    },
    CloseWindow,
    DeleteFile {
        id: String,
    },
    DeleteFolder {
        id: String,
    },
    TrashDirtyFile {
        id: String,
    },
    TrashDirtyFolder {
        id: String,
    },
    /// Several sidebar rows selected with Shift, trashed together.
    DeleteMany {
        targets: Vec<SidebarTarget>,
    },
    /// A new workspace folder was picked; ask whether to copy the current
    /// note into it before switching.
    SwitchWorkspace {
        new_dir: PathBuf,
    },
    /// Ctrl+S on a tab whose file another program changed (or deleted)
    /// since the tab read it.
    ExternalChange {
        id: String,
        deleted: bool,
    },
}

/// What to resume after an untitled tab is saved with a chosen name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PendingAfterSave {
    CloseTab(String),
    CloseWindow,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditorContextMenu {
    pub position: Point<Pixels>,
    pub is_table: bool,
    pub is_link: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkEditorState {
    pub tab_id: String,
    pub revision: u64,
    pub full_range: Range<usize>,
    pub label: String,
    pub url: String,
}

/// Headings of one tab revision, with the `ParseMeta::generation` used in
/// WYSIWYG mode (`None` for Raw mode's lightweight scan).
pub(crate) struct OutlineCache {
    pub tab_id: String,
    pub revision: u64,
    pub parse_gen: Option<u64>,
    pub items: Arc<Vec<crate::model::outline::OutlineEntry>>,
    pub raw_fences: Arc<Vec<crate::model::outline::RawFence>>,
    pub max_chars: usize,
}

pub struct LiteMarkApp {
    pub tabs: Vec<DocumentTab>,
    pub active_tab_id: String,
    pub workspace: Tracked<WorkspaceDirectory>,
    /// The sidebar tree for a workspace generation and pending create row,
    /// so a render (each keystroke, hover or scroll) doesn't rebuild it.
    /// Theme colours the input fields were last given.
    field_colors: Option<[Rgba; 4]>,
    /// Bumped by every rescan; a background scan applies only if unchanged.
    scan_generation: u64,
    rescan_requested: bool,
    sidebar_tree: RefCell<Option<SidebarTreeCache>>,
    /// Search results for one `(workspace generation, query)`.
    #[allow(clippy::type_complexity)]
    sidebar_search: RefCell<Option<(u64, String, std::rc::Rc<Vec<SidebarTreeItem>>)>>,
    pub settings: EditorSettings,
    pub show_sidebar: bool,
    pub show_find_replace: bool,
    pub show_replace_row: bool,
    pub show_shortcuts_modal: bool,
    pub show_pdf_modal: bool,
    pub show_pdf_export_modal: bool,
    pub show_about_modal: bool,
    pub open_menu: Option<MenuId>,
    pub menu_selected_ix: Option<usize>,
    pub menu_open_submenu_ix: Option<usize>,
    pub submenu_selected_ix: Option<usize>,
    pub menu_items_cache: Vec<MenuItem>,
    /// Currently highlighted sidebar item (drives row highlight and the
    /// Delete-key target). Falls back to the active tab's note when None.
    pub selected_target: Option<SidebarTarget>,
    /// Shift-selected range in the sidebar; only honored while
    /// `selected_target` is still its cursor, so any other selection change
    /// drops it.
    pub multi_selection: Option<MultiSelection>,
    /// Notes and folders cut or copied with Ctrl+X / Ctrl+C in the sidebar,
    /// by path, for Ctrl+V to paste. Kept apart from the system clipboard,
    /// like the file trees of other editors.
    pub sidebar_clipboard: Vec<PathBuf>,
    /// The sidebar clipboard came from Ctrl+X: pasting moves instead of copies.
    pub sidebar_clipboard_cut: bool,
    /// True while the sidebar tree owns arrow-key navigation.
    pub sidebar_keyboard: bool,
    pub sidebar_focus_handle: FocusHandle,
    /// Scroll position of the sidebar's virtualized list.
    pub sidebar_scroll: UniformListScrollHandle,
    /// Set when the keyboard moves the sidebar selection; the next frame
    /// scrolls the selected row into view, from this side.
    pub sidebar_scroll_to_selected: Option<ScrollStrategy>,
    pub zen_mode: bool,
    pub zen_notice: bool,
    /// The pointer is over the outline strip or card.
    pub outline_hover: bool,
    /// The card was opened by clicking the strip; it stays until closed.
    pub outline_open: bool,
    pub outline_cache: Option<OutlineCache>,
    pub saved_toast: Option<String>,
    pub show_zoom_hud: bool,
    pub search_query: String,
    pub find_term: String,
    pub replace_term: String,
    pub match_case: bool,
    pub not_found: bool,
    pub focus_handle: FocusHandle,
    pub menu_focus_handle: FocusHandle,
    pub tab_ids: TabIds,
    pub error_message: Option<String>,
    /// The last settings save failed; the error was shown once already.
    settings_save_failed: bool,
    settings_writer: crate::model::settings::SettingsWriter,
    /// The window is closing and its last settings write failed: the
    /// error has been shown, and the next close quits regardless.
    settings_exit_warned: bool,
    pub prompt: Option<Prompt>,
    pub prompt_focus_handle: FocusHandle,
    pub prompt_selected_ix: usize,
    pub save_as_tab: Option<String>,
    pub pending_after_save: Option<PendingAfterSave>,
    pub editor_paint: Rc<RefCell<EditorPaint>>,
    pub note_image_cache: Entity<crate::ui::note_images::NoteImageCache>,
    /// Formulas drawn for the editor, shared by every tab.
    pub math_cache: Entity<crate::ui::math_images::MathImageCache>,
    /// Tabs closed since the last frame (any path: tab strip, Ctrl+W,
    /// discard, workspace delete/move). The next render tells
    /// `note_image_cache` to release pictures no open tab references.
    pub(crate) closed_tab_ids: Vec<String>,
    /// The speed test's meter and tour; `None` unless the test or its
    /// overlay is on, so normal frames pay one check.
    speed_probe: Option<Rc<RefCell<speed_test::SpeedProbe>>>,
    /// The results card after a speed test.
    speed_report: Option<speed_test::SpeedReport>,
    /// Run folders of test notes not deleted yet: each goes once no tab
    /// shows its note and no test uses it.
    speed_note_dirs: Vec<PathBuf>,
    /// Size of the note the speed test generates (smaller in tests).
    speed_note_bytes: usize,
    /// Folder each run makes its own private folder in (one per test in
    /// tests).
    speed_note_base: PathBuf,
    /// Counts runs, so a late note write from a cancelled run is ignored.
    speed_runs: u64,
    /// The exit code `litemark --speed-test` quits with, once it is done.
    speed_exit_code: Option<i32>,
    /// Error toast queued when a deferred tab fails synchronous load on
    /// activation; flushed by `ensure_active_tab_loaded`.
    pending_deferred_toast: Option<String>,
    /// Ids of tabs being loaded asynchronously after activation.
    deferred_loading_tabs: std::collections::HashSet<String>,
    /// Word count of the selection, keyed by tab id, revision and range, so
    /// a frame (caret blink, hover) doesn't rescan a large selection.
    selection_words: Option<(String, u64, Range<usize>, Option<usize>)>,
    pub editor_scroll: ScrollHandle,
    /// Tab, view mode, caret and length the editor last scrolled to follow, so
    /// only a real edit, mode switch, or caret move scrolls (not the wheel or a repaint).
    caret_followed: Option<(String, ViewMode, Range<usize>, usize)>,
    /// Deferred re-alignment for an Outline or Find jump, run once after the
    /// destination's shaping band (tables/images) has been measured.
    pending_scroll: Option<scroll::PendingScroll>,
    #[cfg(test)]
    pub(crate) render_count: usize,
    scroll_momentum: crate::ui::editor::ScrollMomentum,
    /// Clock for touchpad momentum. `None` is the real clock; tests set and
    /// advance it so the coast doesn't depend on how fast the machine runs.
    pub(crate) scroll_clock: Option<std::time::Instant>,
    pub find_field: Entity<LineField>,
    pub replace_field: Entity<LineField>,
    pub link_editor: Option<LinkEditorState>,
    pub link_label_field: Entity<LineField>,
    pub link_url_field: Entity<LineField>,
    pub pending_link_focus: Option<TextInput>,
    /// Shared with the editor element, so a frame borrows the hits
    /// instead of copying every match.
    pub find_hits: Rc<Vec<Range<usize>>>,
    pub find_index: Option<usize>,
    /// `(tab_id, revision, term, match_case)` that `find_hits` was computed for.
    find_hits_key: Option<(String, u64, String, bool)>,
    pub applied_focus: Option<FocusSlot>,
    pub close_hook_installed: bool,
    pub allow_window_close: bool,
    /// Notes bigger than this are read on a background thread when opened.
    async_read_bytes: u64,
    /// The big note being read in the background, if any.
    note_loading: Option<PathBuf>,
    /// Big notes waiting for the one being read.
    read_queue: std::collections::VecDeque<tabs::PendingRead>,
    /// Tabs whose Ctrl+S is writing on a background thread.
    saves_in_flight: std::collections::HashSet<String>,
    /// Tabs that got another Ctrl+S while saving: write again afterwards.
    resave_after: std::collections::HashSet<String>,
    /// Tabs to close as soon as their save has landed (closed mid-write).
    close_after_save: std::collections::HashSet<String>,
    /// The user asked to close while a save was still writing.
    close_when_saved: bool,
    pub selecting: bool,
    pub zoom_epoch: u64,
    pub toast_epoch: u64,
    /// An update check is running; further checks are ignored until it ends.
    update_check_running: bool,
    /// The PDF whose text is being extracted in the background, if any.
    pdf_opening: Option<PathBuf>,
    /// PDFs to open after that one.
    pdf_queue: std::collections::VecDeque<PathBuf>,
    /// Unsaved text of big open notes, shared with the content search, by
    /// tab id with the revision and length it was copied at.
    pub(crate) search_text_cache: std::collections::HashMap<String, (u64, usize, Arc<str>)>,
    /// A PDF export is currently running in the background.
    pdf_exporting: bool,
    pub available_update: Option<ReleaseInfo>,
    pub pending_find_focus: bool,
    pub pending_rename_focus: bool,
    pub sidebar_menu: Option<SidebarMenu>,
    pub workspace_menu_open: bool,
    /// Recent folders that still exist, checked when the workspace menu
    /// opens rather than on every frame it is open.
    workspace_menu_recents: Vec<PathBuf>,
    /// The active tab's file last added to the recent notes, so it is added
    /// once per switch (and "Clear recent" isn't undone by the next frame).
    recent_seen: Option<PathBuf>,
    /// Recent notes that still exist, checked when the File menu opens
    /// rather than on every frame it is open.
    recent_menu_cache: Option<Vec<PathBuf>>,
    /// The open tabs or recent notes changed since settings.json was last
    /// written. They are written a moment later, or when the window closes,
    /// so switching tabs quickly doesn't write the file each time.
    tab_settings_dirty: bool,
    /// A delayed write of the tab settings is already scheduled.
    tab_settings_save_pending: bool,
    /// Drafts of unsaved notes, kept for recovery after a crash.
    drafts: drafts::DraftState,
    pub rename_target: Option<SidebarTarget>,
    pub rename_value: String,
    pub rename_field: Entity<LineField>,
    pub create_draft: Option<SidebarCreate>,
    pub create_field: Entity<LineField>,
    pub search_field: Entity<LineField>,
    /// The Ctrl+P pop-up, while it is open, and its text field.
    pub(crate) quick_open: Option<QuickOpen>,
    pub quick_open_field: Entity<LineField>,
    /// Number of the content search that may still report back.
    quick_open_epoch: Arc<AtomicU64>,
    /// Which notes link to which, built in the background.
    pub(crate) links: link_index::LinkState,
    pub pending_create_focus: bool,
    pub field_owns_keys: bool,
    pub field_focus: TextInput,
    pub bounds_subscription: Option<Subscription>,
    pub activation_subscription: Option<Subscription>,
    pub table_picker_size: (usize, usize),
    pub editor_context_menu: Option<EditorContextMenu>,
    pub table_hover: Option<crate::ui::table_chrome::TableHover>,
    pub table_hot: Option<crate::ui::table_chrome::TableHot>,
    pub table_pressed: bool,
    pub table_drag: Option<crate::ui::table_chrome::TableDrag>,
    /// A picture being resized with its corner handle.
    pub image_drag: Option<crate::ui::note_images::ImageDrag>,
    /// URL of the link under the pointer (WYSIWYG), so a move onto or off
    /// a link repaints its hover tint and tooltip.
    pub hovered_link: Option<String>,
    /// True while the mouse button that started a table drag is still held.
    /// Survives a modifier cancel of the visual drag so later chords cannot
    /// edit the note until that press ends (mouse-up anywhere, next mouse-down,
    /// a move with no button, a MouseExited with no button, focus loss,
    /// Escape, right-click, or a non-drag chrome/checkbox click). A leave
    /// that still has a button (X11, no grab) does not end the press.
    pub table_drag_press_held: bool,
    /// Byte the open table menu should edit. Empty means the caret.
    pub table_action_anchor: Option<usize>,
    title_drag_armed: Rc<Cell<bool>>,
}

impl LiteMarkApp {
    /// The main window. With `ephemeral` (`litemark --speed-test`) it reads
    /// the user's settings for the look but never writes them, and leaves
    /// their drafts, saved tabs and notes folder alone.
    pub fn new(initial_file: Option<PathBuf>, ephemeral: bool, cx: &mut Context<Self>) -> Self {
        // A speed test the app crashed or was killed in left its note behind.
        crate::speed_test::remove_stale_run_dirs_in_background(crate::speed_test::note_base());
        // Asked before the first save can create the file.
        let settings_saved_before = EditorSettings::saved_before();
        let mut settings = EditorSettings::load();
        // A file opened from the file manager is for a quick read: no sidebar,
        // whatever the saved preference (which stays untouched).
        let show_sidebar = settings.show_sidebar && initial_file.is_none();
        let settings_warning = settings.save_blocked.clone().filter(|_| !ephemeral);
        if ephemeral {
            // Every settings write stops here, quietly (see `save_settings`).
            settings.save_blocked = Some("speed test window".into());
            settings.check_for_updates = false;
        }
        // Told once here; save_settings stays quiet about it afterwards.
        let settings_save_failed = settings.save_blocked.is_some();
        // Reopen the folder the user last switched to; fall back to the
        // default notes folder when it is gone.
        let notes_dir = match settings.workspace_folder.clone().filter(|p| p.is_dir()) {
            Some(dir) => dir,
            None => {
                let dir = get_or_create_notes_dir(settings_saved_before);
                if initial_file.is_none() && !ephemeral {
                    seed_welcome_note(&dir);
                }
                dir
            }
        };

        let mut tab_ids = TabIds::new();
        let first_id = tab_ids.alloc();
        let mut error_message = settings_warning;
        let mut opened_initial = false;
        let (workspace, initial_tab, rescan_requested) = if let Some(path) = initial_file {
            let name = path
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Untitled.md".into());
            match read_note_loaded(&path) {
                Ok(loaded) => {
                    let tab =
                        DocumentTab::from_loaded(first_id.clone(), name, loaded, Some(path), None);
                    opened_initial = true;
                    let folder_name = notes_dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("Notes")
                        .to_string();
                    let empty_ws = WorkspaceDirectory {
                        folder_name,
                        folder_path: notes_dir,
                        is_linked_to_local_disk: true,
                        folders: Vec::new(),
                        files: Vec::new(),
                        scan_truncated: false,
                    };
                    (empty_ws, tab, true)
                }
                Err(err) => {
                    seed_welcome_note(&notes_dir);
                    let workspace = scan_workspace_dir(&notes_dir, settings.show_code_files);
                    error_message = Some(err);
                    let tab = Self::welcome_tab(&workspace, first_id.clone());
                    (workspace, tab, false)
                }
            }
        } else {
            let workspace = scan_workspace_dir(&notes_dir, settings.show_code_files);
            let tab = Self::welcome_tab(&workspace, first_id.clone());
            (workspace, tab, false)
        };
        if workspace.scan_truncated && error_message.is_none() {
            error_message = Some(scan_truncated_message());
        }

        let app_handle = cx.weak_entity();
        let find_field = cx.new({
            let app_handle = app_handle.clone();
            move |cx| {
                LineField::new(
                    cx,
                    "find-field",
                    "Find in document...",
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |text, app| {
                            app_handle
                                .update(app, |this, cx| {
                                    this.find_term = text.to_string();
                                    this.find_index = None;
                                    this.refresh_find();
                                    cx.notify();
                                })
                                .ok();
                        }
                    }),
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |_text, previous, app| {
                            app_handle
                                .update(app, |this, cx| {
                                    if previous {
                                        this.find_previous();
                                    } else {
                                        this.find_next();
                                    }
                                    cx.notify();
                                })
                                .ok();
                        }
                    }),
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |app| {
                            app_handle
                                .update(app, |this, cx| this.claim_field(TextInput::Find, cx))
                                .ok();
                        }
                    }),
                )
            }
        });
        let replace_field = cx.new({
            let app_handle = app_handle.clone();
            move |cx| {
                LineField::new(
                    cx,
                    "replace-field",
                    "Replace with...",
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |text, app| {
                            app_handle
                                .update(app, |this, cx| {
                                    this.replace_term = text.to_string();
                                    cx.notify();
                                })
                                .ok();
                        }
                    }),
                    Arc::new(|_text, _previous, _app| {}),
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |app| {
                            app_handle
                                .update(app, |this, cx| this.claim_field(TextInput::Replace, cx))
                                .ok();
                        }
                    }),
                )
            }
        });
        let link_label_field = cx.new({
            let app_handle = app_handle.clone();
            move |cx| {
                LineField::new(
                    cx,
                    "link-label-field",
                    "Link text",
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |text, app| {
                            let text = text.to_string();
                            app_handle
                                .update(app, |this, cx| {
                                    if let Some(editor) = this.link_editor.as_mut() {
                                        editor.label = text;
                                    }
                                    cx.notify();
                                })
                                .ok();
                        }
                    }),
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |_text, _previous, app| {
                            let app_handle = app_handle.clone();
                            app.defer(move |app| {
                                app_handle
                                    .update(app, |this, cx| {
                                        this.commit_link_editor(cx);
                                        cx.notify();
                                    })
                                    .ok();
                            });
                        }
                    }),
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |app| {
                            app_handle
                                .update(app, |this, cx| this.claim_field(TextInput::LinkLabel, cx))
                                .ok();
                        }
                    }),
                )
            }
        });
        let link_url_field = cx.new({
            let app_handle = app_handle.clone();
            move |cx| {
                LineField::new(
                    cx,
                    "link-url-field",
                    "https://...",
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |text, app| {
                            let text = text.to_string();
                            app_handle
                                .update(app, |this, cx| {
                                    if let Some(editor) = this.link_editor.as_mut() {
                                        editor.url = text;
                                    }
                                    cx.notify();
                                })
                                .ok();
                        }
                    }),
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |_text, _previous, app| {
                            let app_handle = app_handle.clone();
                            app.defer(move |app| {
                                app_handle
                                    .update(app, |this, cx| {
                                        this.commit_link_editor(cx);
                                        cx.notify();
                                    })
                                    .ok();
                            });
                        }
                    }),
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |app| {
                            app_handle
                                .update(app, |this, cx| this.claim_field(TextInput::LinkUrl, cx))
                                .ok();
                        }
                    }),
                )
            }
        });
        let rename_field = cx.new({
            let app_handle = app_handle.clone();
            move |cx| {
                LineField::new(
                    cx,
                    "rename-field",
                    "New name",
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |text, app| {
                            app_handle
                                .update(app, |this, cx| {
                                    this.rename_value = text.to_string();
                                    cx.notify();
                                })
                                .ok();
                        }
                    }),
                    Self::rename_field_submit(app_handle.clone()),
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |app| {
                            app_handle
                                .update(app, |this, cx| this.claim_field(TextInput::Rename, cx))
                                .ok();
                        }
                    }),
                )
            }
        });

        let create_field = cx.new({
            let app_handle = app_handle.clone();
            move |cx| {
                LineField::new(
                    cx,
                    "create-field",
                    "Name",
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |_text, app| {
                            app_handle.update(app, |_, cx| cx.notify()).ok();
                        }
                    }),
                    Self::create_field_submit(app_handle.clone()),
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |app| {
                            app_handle
                                .update(app, |this, cx| this.claim_field(TextInput::Create, cx))
                                .ok();
                        }
                    }),
                )
            }
        });

        let search_field = cx.new({
            let app_handle = app_handle.clone();
            move |cx| {
                LineField::new(
                    cx,
                    "search-field",
                    "Search notes",
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |text, app| {
                            let text = text.to_string();
                            app_handle
                                .update(app, |this, cx| {
                                    this.search_query = text;
                                    this.multi_selection = None;
                                    cx.notify();
                                })
                                .ok();
                        }
                    }),
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |_text, _previous, app| {
                            app_handle
                                .update(app, |this, cx| {
                                    this.search_enter(cx);
                                    cx.notify();
                                })
                                .ok();
                        }
                    }),
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |app| {
                            app_handle
                                .update(app, |this, cx| this.claim_field(TextInput::Search, cx))
                                .ok();
                        }
                    }),
                )
            }
        });

        let quick_open_field = cx.new({
            let app_handle = app_handle.clone();
            move |cx| {
                LineField::new(
                    cx,
                    "quick-open-field",
                    "Search notes",
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |text, app| {
                            let text = text.to_string();
                            app_handle
                                .update(app, |this, cx| this.quick_open_query_changed(text, cx))
                                .ok();
                        }
                    }),
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |_text, _previous, app| {
                            // Enter arrives while the field is being updated, and
                            // activating clears that same field. Wait until the
                            // update is over.
                            let app_handle = app_handle.clone();
                            app.defer(move |app| {
                                app_handle
                                    .update(app, |this, cx| this.quick_open_activate(None, cx))
                                    .ok();
                            });
                        }
                    }),
                    Arc::new({
                        let app_handle = app_handle.clone();
                        move |app| {
                            app_handle
                                .update(app, |this, cx| this.claim_field(TextInput::QuickOpen, cx))
                                .ok();
                        }
                    }),
                )
            }
        });

        let initial_selected = initial_tab.workspace_file_id.clone();

        let (settings_writer, settings_written) = crate::model::settings::SettingsWriter::spawn();
        Self::watch_settings_writes(settings_written, cx);
        let mut app = Self {
            tabs: vec![initial_tab],
            active_tab_id: first_id,
            selected_target: initial_selected.map(SidebarTarget::File),
            multi_selection: None,
            sidebar_clipboard: Vec::new(),
            sidebar_clipboard_cut: false,
            workspace: workspace.into(),
            field_colors: None,
            scan_generation: 0,
            rescan_requested,
            sidebar_tree: RefCell::new(None),
            sidebar_search: RefCell::new(None),
            settings,
            show_sidebar,
            show_find_replace: false,
            show_replace_row: false,
            show_shortcuts_modal: false,
            show_pdf_modal: false,
            show_pdf_export_modal: false,
            show_about_modal: false,
            open_menu: None,
            menu_selected_ix: None,
            menu_open_submenu_ix: None,
            submenu_selected_ix: None,
            menu_items_cache: Vec::new(),
            sidebar_keyboard: false,
            sidebar_focus_handle: cx.focus_handle(),
            sidebar_scroll: UniformListScrollHandle::new(),
            sidebar_scroll_to_selected: None,
            zen_mode: false,
            zen_notice: false,
            outline_hover: false,
            outline_open: false,
            outline_cache: None,
            saved_toast: None,
            show_zoom_hud: false,
            search_query: String::new(),
            find_term: String::new(),
            replace_term: String::new(),
            match_case: false,
            not_found: false,
            focus_handle: cx.focus_handle(),
            menu_focus_handle: cx.focus_handle(),
            prompt_focus_handle: cx.focus_handle(),
            tab_ids,
            error_message,
            settings_save_failed,
            settings_writer,
            settings_exit_warned: false,
            prompt: None,
            prompt_selected_ix: 0,
            save_as_tab: None,
            pending_after_save: None,
            editor_paint: Rc::new(RefCell::new(EditorPaint::default())),
            note_image_cache: crate::ui::note_images::NoteImageCache::new(cx),
            math_cache: crate::ui::math_images::MathImageCache::new(cx),
            closed_tab_ids: Vec::new(),
            speed_probe: None,
            speed_report: None,
            speed_note_dirs: Vec::new(),
            speed_note_bytes: crate::speed_test::NOTE_BYTES,
            speed_note_base: crate::speed_test::note_base(),
            speed_runs: 0,
            speed_exit_code: None,
            pending_deferred_toast: None,
            deferred_loading_tabs: Default::default(),
            selection_words: None,
            editor_scroll: ScrollHandle::new(),
            caret_followed: None,
            pending_scroll: None,
            #[cfg(test)]
            render_count: 0,
            scroll_momentum: Default::default(),
            scroll_clock: None,
            find_field,
            replace_field,
            link_editor: None,
            link_label_field,
            link_url_field,
            pending_link_focus: None,
            find_hits: Rc::default(),
            find_index: None,
            find_hits_key: None,
            applied_focus: None,
            close_hook_installed: false,
            allow_window_close: false,
            async_read_bytes: ASYNC_READ_BYTES,
            note_loading: None,
            read_queue: Default::default(),
            saves_in_flight: Default::default(),
            resave_after: Default::default(),
            close_after_save: Default::default(),
            close_when_saved: false,
            selecting: false,
            zoom_epoch: 0,
            toast_epoch: 0,
            update_check_running: false,
            pdf_opening: None,
            pdf_queue: Default::default(),
            search_text_cache: Default::default(),
            pdf_exporting: false,
            available_update: None,
            pending_find_focus: false,
            pending_rename_focus: false,
            sidebar_menu: None,
            workspace_menu_open: false,
            workspace_menu_recents: Vec::new(),
            recent_seen: None,
            recent_menu_cache: None,
            tab_settings_dirty: false,
            tab_settings_save_pending: false,
            drafts: drafts::DraftState::new(if ephemeral {
                None
            } else {
                crate::services::drafts::default_drafts_dir()
            }),
            rename_target: None,
            rename_value: String::new(),
            rename_field,
            create_draft: None,
            create_field,
            search_field,
            quick_open: None,
            quick_open_field,
            quick_open_epoch: Arc::new(AtomicU64::new(0)),
            links: Default::default(),
            pending_create_focus: false,
            field_owns_keys: false,
            field_focus: TextInput::Editor,
            bounds_subscription: None,
            activation_subscription: None,
            table_picker_size: (2, 2),
            editor_context_menu: None,
            table_hover: None,
            table_hot: None,
            table_pressed: false,
            table_drag: None,
            image_drag: None,
            hovered_link: None,
            table_drag_press_held: false,
            table_action_anchor: None,
            title_drag_armed: Rc::new(Cell::new(false)),
        };
        if ephemeral {
            return app;
        }
        let reopened = app.restore_saved_tabs(opened_initial);
        let recovered = app.recover_drafts();
        if recovered > 0 {
            let notes = if recovered == 1 { "note" } else { "notes" };
            app.show_toast(
                format!("Recovered unsaved changes in {recovered} {notes}"),
                cx,
            );
        } else if reopened > 0 {
            let notes = if reopened == 1 { "note" } else { "notes" };
            app.show_toast(format!("Reopened {reopened} {notes} from last time"), cx);
        }
        app.start_update_check(cx);
        app
    }

    /// Enter in the rename / save-name field. It runs after the field's own
    /// update: saving an untitled note while closing the window opens the
    /// name box again for the next one, which writes into this same field,
    /// and doing that inside the field's update panicked (an abort in
    /// release, losing the other unsaved notes).
    pub(crate) fn rename_field_submit(app_handle: WeakEntity<Self>) -> FieldSubmit {
        Arc::new(move |text, _previous, app| {
            let text = text.to_string();
            let app_handle = app_handle.clone();
            app.defer(move |app| {
                app_handle
                    .update(app, |this, cx| {
                        if this.save_as_tab.is_some() {
                            this.commit_save_naming(Some(text), cx);
                        } else {
                            this.rename_value = text.clone();
                            this.commit_rename(Some(text), cx);
                        }
                        cx.notify();
                    })
                    .ok();
            });
        })
    }

    /// Enter in the inline create field, deferred for the same reason as
    /// [`Self::rename_field_submit`]: committing may write into this field.
    pub(crate) fn create_field_submit(app_handle: WeakEntity<Self>) -> FieldSubmit {
        Arc::new(move |text, _previous, app| {
            let text = text.to_string();
            let app_handle = app_handle.clone();
            app.defer(move |app| {
                app_handle
                    .update(app, |this, cx| {
                        this.commit_create(text, cx);
                        cx.notify();
                    })
                    .ok();
            });
        })
    }

    #[cfg(test)]
    fn dummy_line_field(cx: &mut Context<Self>, id: &'static str) -> Entity<LineField> {
        cx.new(|cx| {
            LineField::new(
                cx,
                id,
                "",
                Arc::new(|_, _| {}),
                Arc::new(|_, _, _| {}),
                Arc::new(|_| {}),
            )
        })
    }

    /// Headless app for drag-press tests. Does not touch the notes directory.
    #[cfg(test)]
    pub(crate) fn test_new(content: &str, cx: &mut Context<Self>) -> Self {
        let mut tab_ids = TabIds::new();
        let first_id = tab_ids.alloc();
        let tab = DocumentTab::new(
            first_id.clone(),
            "note.md".into(),
            content.to_string(),
            None,
            None,
        );
        let (settings_writer, settings_written) = crate::model::settings::SettingsWriter::spawn();
        Self::watch_settings_writes(settings_written, cx);
        Self {
            tabs: vec![tab],
            active_tab_id: first_id,
            selected_target: None,
            multi_selection: None,
            sidebar_clipboard: Vec::new(),
            sidebar_clipboard_cut: false,
            workspace: WorkspaceDirectory {
                folder_name: "test".into(),
                folder_path: PathBuf::from("/tmp/litemark-table-drag-test"),
                is_linked_to_local_disk: false,
                folders: Vec::new(),
                files: Vec::new(),
                scan_truncated: false,
            }
            .into(),
            field_colors: None,
            scan_generation: 0,
            rescan_requested: false,
            sidebar_tree: RefCell::new(None),
            sidebar_search: RefCell::new(None),
            // Never touch the real settings file from a test.
            settings: EditorSettings {
                check_for_updates: false,
                save_blocked: Some("test".into()),
                ..EditorSettings::default()
            },
            show_sidebar: true,
            show_find_replace: false,
            show_replace_row: false,
            show_shortcuts_modal: false,
            show_pdf_modal: false,
            show_pdf_export_modal: false,
            show_about_modal: false,
            open_menu: None,
            menu_selected_ix: None,
            menu_open_submenu_ix: None,
            submenu_selected_ix: None,
            menu_items_cache: Vec::new(),
            sidebar_keyboard: false,
            sidebar_focus_handle: cx.focus_handle(),
            sidebar_scroll: UniformListScrollHandle::new(),
            sidebar_scroll_to_selected: None,
            zen_mode: false,
            zen_notice: false,
            outline_hover: false,
            outline_open: false,
            outline_cache: None,
            saved_toast: None,
            show_zoom_hud: false,
            search_query: String::new(),
            find_term: String::new(),
            replace_term: String::new(),
            match_case: false,
            not_found: false,
            focus_handle: cx.focus_handle(),
            menu_focus_handle: cx.focus_handle(),
            prompt_focus_handle: cx.focus_handle(),
            tab_ids,
            error_message: None,
            settings_save_failed: true,
            settings_writer,
            settings_exit_warned: false,
            prompt: None,
            prompt_selected_ix: 0,
            save_as_tab: None,
            pending_after_save: None,
            editor_paint: Rc::new(RefCell::new(EditorPaint::default())),
            note_image_cache: crate::ui::note_images::NoteImageCache::new(cx),
            math_cache: crate::ui::math_images::MathImageCache::new(cx),
            closed_tab_ids: Vec::new(),
            speed_probe: None,
            speed_report: None,
            speed_note_dirs: Vec::new(),
            speed_note_bytes: crate::speed_test::NOTE_BYTES,
            speed_note_base: crate::speed_test::note_base(),
            speed_runs: 0,
            speed_exit_code: None,
            pending_deferred_toast: None,
            deferred_loading_tabs: Default::default(),
            selection_words: None,
            editor_scroll: ScrollHandle::new(),
            caret_followed: None,
            pending_scroll: None,
            #[cfg(test)]
            render_count: 0,
            scroll_momentum: Default::default(),
            scroll_clock: None,
            find_field: Self::dummy_line_field(cx, "find-field"),
            replace_field: Self::dummy_line_field(cx, "replace-field"),
            link_editor: None,
            link_label_field: Self::dummy_line_field(cx, "link-label-field"),
            link_url_field: Self::dummy_line_field(cx, "link-url-field"),
            pending_link_focus: None,
            find_hits: Rc::default(),
            find_index: None,
            find_hits_key: None,
            applied_focus: None,
            close_hook_installed: false,
            allow_window_close: false,
            async_read_bytes: ASYNC_READ_BYTES,
            note_loading: None,
            read_queue: Default::default(),
            saves_in_flight: Default::default(),
            resave_after: Default::default(),
            close_after_save: Default::default(),
            close_when_saved: false,
            selecting: false,
            zoom_epoch: 0,
            toast_epoch: 0,
            update_check_running: false,
            pdf_opening: None,
            pdf_queue: Default::default(),
            search_text_cache: Default::default(),
            pdf_exporting: false,
            available_update: None,
            pending_find_focus: false,
            pending_rename_focus: false,
            sidebar_menu: None,
            workspace_menu_open: false,
            workspace_menu_recents: Vec::new(),
            recent_seen: None,
            recent_menu_cache: None,
            tab_settings_dirty: false,
            tab_settings_save_pending: false,
            drafts: drafts::DraftState::new(None),
            rename_target: None,
            rename_value: String::new(),
            rename_field: Self::dummy_line_field(cx, "rename-field"),
            create_draft: None,
            create_field: Self::dummy_line_field(cx, "create-field"),
            search_field: Self::dummy_line_field(cx, "search-field"),
            quick_open: None,
            quick_open_field: Self::dummy_line_field(cx, "quick-open-field"),
            quick_open_epoch: Arc::new(AtomicU64::new(0)),
            links: Default::default(),
            pending_create_focus: false,
            field_owns_keys: false,
            field_focus: TextInput::Editor,
            bounds_subscription: None,
            activation_subscription: None,
            table_picker_size: (2, 2),
            editor_context_menu: None,
            table_hover: None,
            table_hot: None,
            table_pressed: false,
            table_drag: None,
            image_drag: None,
            hovered_link: None,
            table_drag_press_held: false,
            table_action_anchor: None,
            title_drag_armed: Rc::new(Cell::new(false)),
        }
    }

    fn welcome_tab(workspace: &WorkspaceDirectory, id: String) -> DocumentTab {
        if let Some(file) = workspace
            .files
            .iter()
            .find(|file| file.name == "Welcome.md")
        {
            if let Ok(loaded) = read_note_loaded(&file.path) {
                return DocumentTab::from_loaded(
                    id,
                    file.name.clone(),
                    loaded,
                    Some(file.path.clone()),
                    Some(file.id.clone()),
                );
            }
        }
        DocumentTab::new(
            id,
            "Welcome.md".into(),
            INITIAL_MARKDOWN.to_string(),
            None,
            None,
        )
    }

    fn input_blocked(&self) -> bool {
        self.prompt.is_some() || self.quick_open.is_some()
    }

    fn text_field_focused(&self, window: &Window, cx: &App) -> bool {
        self.find_field.read(cx).is_focused(window)
            || self.replace_field.read(cx).is_focused(window)
            || self.link_label_field.read(cx).is_focused(window)
            || self.link_url_field.read(cx).is_focused(window)
            || self.rename_field.read(cx).is_focused(window)
            || self.create_field.read(cx).is_focused(window)
            || self.search_field.read(cx).is_focused(window)
            || self.quick_open_field.read(cx).is_focused(window)
    }

    fn show_error(&mut self, message: impl Into<String>) {
        self.error_message = Some(message.into());
    }

    /// Save settings, telling the user when it fails. A failure that keeps
    /// happening (full disk, read-only config folder) is shown only once.
    fn save_settings(&mut self) {
        // Every write includes the tab settings, so none are pending after it.
        self.tab_settings_dirty = false;
        // A blocked save fails at once without touching the disk.
        if let Some(reason) = self.settings.save_blocked.clone() {
            if !self.settings_save_failed {
                self.show_error(reason);
            }
            self.settings_save_failed = true;
            return;
        }
        // The outcome arrives through `watch_settings_writes` once written.
        self.settings_writer.save(&self.settings);
    }

    /// Report each background settings write as soon as it lands, instead
    /// of waiting for the next save to look.
    fn watch_settings_writes(
        mut written: futures::channel::mpsc::UnboundedReceiver<()>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            while written.next().await.is_some() {
                let alive = this
                    .update(cx, |this, cx| {
                        if this.report_settings_result() {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    /// Show the outcome of the last background settings write. Returns
    /// whether an error was newly shown.
    pub(crate) fn report_settings_result(&mut self) -> bool {
        match self.settings_writer.take_result() {
            Some(Ok(())) => {
                self.settings_save_failed = false;
                false
            }
            Some(Err(err)) => {
                let shown = !self.settings_save_failed;
                if shown {
                    self.show_error(err);
                }
                self.settings_save_failed = true;
                shown
            }
            None => false,
        }
    }

    /// For a failed write: save, export, create, rename, move, copy or
    /// trash. On Windows an access-denied error gets the Controlled Folder
    /// Access hint. Reads don't use this, since that feature only blocks
    /// writes.
    fn show_file_error(&mut self, message: impl Into<String>) {
        self.show_error(crate::services::fs_service::with_access_denied_hint(
            message.into(),
        ));
    }

    fn show_toast(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.saved_toast = Some(message.into());
        self.toast_epoch = self.toast_epoch.wrapping_add(1);
        cx.notify();
        let epoch = self.toast_epoch;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(TRANSIENT_TTL_MS))
                .await;
            this.update(cx, |this, cx| {
                if this.toast_epoch == epoch {
                    this.saved_toast = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn flash_zoom(&mut self, cx: &mut Context<Self>) {
        self.show_zoom_hud = true;
        self.zoom_epoch = self.zoom_epoch.wrapping_add(1);
        let epoch = self.zoom_epoch;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(TRANSIENT_TTL_MS))
                .await;
            this.update(cx, |this, cx| {
                if this.zoom_epoch == epoch {
                    this.show_zoom_hud = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
}

fn planned_title_fallback() -> String {
    "Saved".into()
}

#[cfg(test)]
#[path = "table_drag_handler_tests.rs"]
mod table_drag_handler_tests;

#[cfg(test)]
#[path = "viewport_culling_tests.rs"]
mod viewport_culling_tests;

// Linux only for now: the records were made there, and nobody has compared
// frames drawn on Windows or macOS with them yet.
#[cfg(all(test, target_os = "linux"))]
#[path = "frame_record_tests.rs"]
mod frame_record_tests;

#[cfg(test)]
#[path = "speed_test_app_tests.rs"]
mod speed_test_app_tests;

#[cfg(all(test, feature = "heap-count", not(feature = "mimalloc")))]
#[path = "memory_bench_tests.rs"]
mod memory_bench_tests;

#[cfg(test)]
#[path = "outline_tests.rs"]
mod outline_tests;

#[cfg(test)]
#[path = "note_drop_tests.rs"]
mod note_drop_tests;

#[cfg(test)]
#[path = "note_image_tests.rs"]
mod note_image_tests;

#[cfg(test)]
#[path = "note_asset_tests.rs"]
mod note_asset_tests;

#[cfg(test)]
#[path = "math_tests.rs"]
mod math_tests;

#[cfg(test)]
#[path = "m8_link_app_tests.rs"]
mod m8_link_app_tests;

#[cfg(test)]
#[path = "disk_change_tests.rs"]
mod disk_change_tests;

#[cfg(test)]
#[path = "typing_tests.rs"]
mod typing_tests;

#[cfg(test)]
#[path = "find_panel_tests.rs"]
mod find_panel_tests;

impl crate::ui::text_editor::EditorContentSource for LiteMarkApp {
    fn editor_content(&self) -> &str {
        // With no active tab, render() paints a fallback Welcome tab built
        // from INITIAL_MARKDOWN; hand the editor that same text so its
        // zero-copy line slices aren't taken from an empty string.
        self.active_tab()
            .map(|tab| tab.content.as_str())
            .unwrap_or(INITIAL_MARKDOWN)
    }

    fn needs_follow_caret(&self) -> bool {
        self.needs_follow_caret_check()
    }

    fn follow_caret_after_paint(&mut self, window: &mut Window) -> bool {
        self.follow_caret_after_paint_impl(window)
    }

    fn anchor_scroll_after_paint(&mut self, delta: Pixels, total_height: Pixels) -> bool {
        self.anchor_scroll_after_paint_impl(delta, total_height)
    }
}

#[cfg(test)]
#[path = "pdf_open_tests.rs"]
mod pdf_open_tests;

/// Notes above this size (1 MB) are read off the UI thread.
const ASYNC_READ_BYTES: u64 = 1024 * 1024;

#[cfg(test)]
#[path = "async_save_tests.rs"]
mod async_save_tests;

#[cfg(test)]
#[path = "background_scan_tests.rs"]
mod background_scan_tests;

#[cfg(test)]
#[path = "sidebar_render_tests.rs"]
mod sidebar_render_tests;

#[cfg(test)]
#[path = "sidebar_clipboard_tests.rs"]
mod sidebar_clipboard_tests;

#[cfg(test)]
#[path = "tab_restore_tests.rs"]
mod tab_restore_tests;

#[cfg(test)]
#[path = "linked_notes_tests.rs"]
mod linked_notes_tests;
#[cfg(test)]
#[path = "quick_open_tests.rs"]
mod quick_open_tests;
