//! Menu and shortcut command handlers: tabs, files, view settings, clipboard.

use super::*;
use crate::markdown::image::is_network_path;

impl LiteMarkApp {
    pub(super) fn clear_table_drag_press(&mut self) -> bool {
        let changed = self.table_drag_press_held || self.table_pressed;
        self.table_drag_press_held = false;
        self.table_pressed = false;
        changed
    }

    /// Clears transient editor interaction state (hovers, drags, context menu,
    /// pending formats, IME composition, and cached layout height) when
    /// switching view modes or changing the active tab.
    pub(super) fn reset_editor_transient_state(&mut self) {
        self.table_hover = None;
        self.table_hot = None;
        self.table_drag = None;
        self.clear_table_drag_press();
        self.cancel_image_drag();
        self.selecting = false;
        self.dismiss_editor_context_menu();
        self.close_link_editor();
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == self.active_tab_id) {
            tab.pending_formats = ActiveFormats::default();
            tab.finish_ime_composition();
            tab.picture_raw_line = None;
            tab.pending_table_col = None;
        }
        self.editor_paint.borrow_mut().reset_for_switch();
    }

    /// Switches the active tab to `id`, clearing transient editor state and
    /// snapping the newly active tab's caret out of WYSIWYG-hidden regions.
    pub(super) fn activate_tab(&mut self, id: String) {
        if self.active_tab_id == id {
            return;
        }
        self.reset_editor_transient_state();
        if let Some(tab) = self.active_tab_mut() {
            tab.release_parse_cache();
        }
        self.drop_painted_document_data();
        self.outline_cache = None;
        self.active_tab_id = id;
        self.try_load_active_deferred_sync();
        if self.effective_view_mode() == ViewMode::Wysiwyg {
            if let Some(tab) = self.active_tab_mut() {
                tab.snap_wysiwyg_table_delimiter();
            }
        }
        self.refresh_find();
    }

    /// End any picture or table drag: the window lost focus, or the mouse was
    /// pressed outside the editor. True if there was something to end.
    pub(super) fn cancel_drags(&mut self) -> bool {
        self.cancel_image_drag() | self.table_drag.take().is_some() | self.clear_table_drag_press()
    }

    /// Pointer left the window. Only a no-button exit ends the press:
    /// - Wayland: the implicit grab delivers MouseUp (`on_mouse_up_out`)
    ///   before Leave, so this event usually has no button.
    /// - X11: no grab, so XI_Leave arrives mid-press (`pressed_button` Some).
    ///   Keep the latch until the press really ends (no-button move, next
    ///   down, focus loss, Escape/CloseModal, right-click).
    /// - Windows: SetCapture, so MouseUp still arrives outside.
    ///
    /// A held exit keeps `table_drag` so an X11 re-entry can continue the
    /// drop preview. The latch stays set either way until the press ends.
    pub(super) fn handle_mouse_exit(&mut self, event: &MouseExitEvent) -> bool {
        if event.pressed_button.is_some() {
            return false;
        }
        self.cancel_drags() | self.table_hot.take().is_some()
    }

    pub(super) fn handle_close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cancel_image_drag() {
            cx.notify();
            return;
        }
        self.clear_table_drag_press();
        if self.table_drag.take().is_some() {
            cx.notify();
            return;
        }
        // Esc stops a running speed test first, stuck or not.
        if self.cancel_speed_test(cx) {
            return;
        }
        if self.quick_open.is_some() {
            self.close_quick_open(cx);
        } else if self.editor_context_menu.is_some() {
            self.dismiss_editor_context_menu();
        } else if self.link_editor.is_some() {
            self.close_link_editor();
        } else if self.workspace_menu_open {
            self.workspace_menu_open = false;
        } else if self.sidebar_menu.is_some() {
            self.sidebar_menu = None;
        } else if self.rename_target.is_some() || self.save_as_tab.is_some() {
            self.cancel_rename(cx);
        } else if self.create_draft.is_some() {
            self.cancel_create(cx);
        } else if self.prompt.is_some() {
            self.prompt = None;
        } else if self.error_message.is_some()
            && self.open_menu.is_none()
            && !self.show_about_modal
            && !self.show_shortcuts_modal
            && !self.show_pdf_modal
            && !self.show_pdf_export_modal
            && self.speed_report.is_none()
            && !self.show_find_replace
            && !self.zen_mode
        {
            self.error_message = None;
        } else if self.open_menu.is_some() {
            self.open_menu = None;
            self.menu_selected_ix = None;
            self.menu_open_submenu_ix = None;
        } else if self.show_about_modal {
            self.show_about_modal = false;
        } else if self.speed_report.is_some() {
            self.speed_report = None;
        } else if self.show_shortcuts_modal {
            self.show_shortcuts_modal = false;
        } else if self.show_pdf_export_modal {
            self.show_pdf_export_modal = false;
        } else if self.show_pdf_modal {
            self.show_pdf_modal = false;
        } else if self.show_find_replace {
            self.show_find_replace = false;
            self.refresh_find();
        } else if self.field_focus == TextInput::Search || !self.search_query.is_empty() {
            self.clear_search(cx);
        } else if self.active_multi().is_some() || self.selected_target.is_some() {
            self.multi_selection = None;
            self.selected_target = None;
            self.sidebar_keyboard = false;
        } else if self.show_sidebar && !self.zen_mode && window.viewport_size().width < px(600.0) {
            self.show_sidebar = false;
        } else if self.zen_mode {
            self.handle_exit_zen();
        }
        cx.notify();
    }

    /// Look for a newer release in the background, at most once a day.
    /// Offline or failed checks are silent and retried on the next launch.
    pub(super) fn start_update_check(&mut self, cx: &mut Context<Self>) {
        self.run_update_check(false, cx);
    }

    /// `manual` checks ignore the auto-check setting, the once-per-interval
    /// limit and an earlier dismissal, and always report the outcome.
    pub(super) fn run_update_check(&mut self, manual: bool, cx: &mut Context<Self>) {
        let now = unix_now();
        if !manual
            && (!self.settings.check_for_updates
                || !check_is_due(self.settings.last_update_check, now))
        {
            return;
        }
        if self.update_check_running {
            return;
        }
        self.update_check_running = true;
        if manual {
            self.show_toast("Checking for updates…", cx);
        }
        cx.spawn(async move |this, cx| {
            let release = cx
                .background_executor()
                .spawn(async { fetch_latest_release() })
                .await;
            this.update(cx, |this, cx| {
                this.update_check_running = false;
                let Some(release) = release else {
                    if manual {
                        this.show_toast("Couldn't check for updates", cx);
                    }
                    return;
                };
                this.settings.last_update_check = Some(now);
                let newer = is_newer(current_version(), &release.version);
                if manual {
                    if newer {
                        this.settings.dismissed_update = None;
                        this.saved_toast = None;
                        this.available_update = Some(release);
                    } else {
                        this.show_toast("You're up to date", cx);
                    }
                } else {
                    let dismissed =
                        this.settings.dismissed_update.as_deref() == Some(&release.version);
                    if newer && !dismissed {
                        this.available_update = Some(release);
                    }
                }
                this.save_settings();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn handle_toggle_update_checks(&mut self) {
        self.settings.check_for_updates = !self.settings.check_for_updates;
        if !self.settings.check_for_updates {
            self.available_update = None;
        }
        self.save_settings();
    }

    /// Enter in the search box: select the first match and move keyboard
    /// focus to the list so the arrows walk through the results.
    pub(super) fn search_enter(&mut self, cx: &mut Context<Self>) {
        if let Some(first) = self.sidebar_visible_targets().first().cloned() {
            self.selected_target = Some(first);
            self.multi_selection = None;
            self.field_focus = TextInput::Editor;
            self.field_owns_keys = false;
            self.sidebar_keyboard = true;
        }
        cx.notify();
    }

    /// Empty the search box and hand focus back to the editor.
    pub(super) fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search_query.clear();
        self.search_field
            .update(cx, |field, _cx| field.set_text(""));
        self.field_focus = TextInput::Editor;
        self.field_owns_keys = false;
        self.applied_focus = None;
    }

    pub(super) fn claim_field(&mut self, which: TextInput, cx: &mut Context<Self>) {
        self.field_focus = which;
        self.field_owns_keys = !document_accepts_keystrokes(which);
        self.sidebar_keyboard = sidebar_keyboard_after_claim(self.sidebar_keyboard, which);
        if which == TextInput::Editor {
            self.applied_focus = None;
        }
        cx.notify();
    }

    /// Ctrl+F and the toolbar's search button: show or hide the find panel.
    /// It opens with the find row only; Ctrl+H is the way to the replace row.
    pub(crate) fn toggle_find_panel(&mut self) {
        self.show_find_replace = !self.show_find_replace;
        self.refresh_find();
        if self.show_find_replace {
            self.show_replace_row = false;
            self.pending_find_focus = true;
        } else {
            self.pending_find_focus = false;
            self.applied_focus = None;
            self.field_owns_keys = false;
        }
    }

    pub(super) fn line_field_for_focus(&self) -> Option<Entity<LineField>> {
        match self.field_focus {
            TextInput::Find if self.show_find_replace => Some(self.find_field.clone()),
            TextInput::Replace if self.show_find_replace && self.show_replace_row => {
                Some(self.replace_field.clone())
            }
            TextInput::LinkLabel if self.link_editor.is_some() => {
                Some(self.link_label_field.clone())
            }
            TextInput::LinkUrl if self.link_editor.is_some() => Some(self.link_url_field.clone()),
            TextInput::Rename if self.rename_target.is_some() || self.save_as_tab.is_some() => {
                Some(self.rename_field.clone())
            }
            TextInput::Create if self.create_draft.is_some() => Some(self.create_field.clone()),
            TextInput::Search => Some(self.search_field.clone()),
            TextInput::QuickOpen if self.quick_open.is_some() => {
                Some(self.quick_open_field.clone())
            }
            _ => None,
        }
    }

    /// The platform input handler may still be the editor for a frame after a
    /// field click. Deliver the keystroke to the field that owns it.
    pub(super) fn forward_keystroke_to_field(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let focused = if self.find_field.read(cx).is_focused(window) {
            Some(self.find_field.clone())
        } else if self.replace_field.read(cx).is_focused(window) {
            Some(self.replace_field.clone())
        } else if self.link_label_field.read(cx).is_focused(window) {
            Some(self.link_label_field.clone())
        } else if self.link_url_field.read(cx).is_focused(window) {
            Some(self.link_url_field.clone())
        } else if self.rename_field.read(cx).is_focused(window) {
            Some(self.rename_field.clone())
        } else if self.create_field.read(cx).is_focused(window) {
            Some(self.create_field.clone())
        } else if self.search_field.read(cx).is_focused(window) {
            Some(self.search_field.clone())
        } else if self.quick_open_field.read(cx).is_focused(window) {
            Some(self.quick_open_field.clone())
        } else {
            self.line_field_for_focus()
        };
        let Some(field) = focused else {
            return false;
        };
        let find_id = self.find_field.entity_id();
        let replace_id = self.replace_field.entity_id();
        let written = field.update(cx, |field, cx| field.push_input(text, cx));
        if field.entity_id() == find_id {
            self.find_term = written;
            self.find_index = None;
            self.refresh_find();
        } else if field.entity_id() == replace_id {
            self.replace_term = written;
        } else if field.entity_id() == self.link_label_field.entity_id() {
            if let Some(editor) = self.link_editor.as_mut() {
                editor.label = written;
            }
        } else if field.entity_id() == self.link_url_field.entity_id() {
            if let Some(editor) = self.link_editor.as_mut() {
                editor.url = written;
            }
        } else if field.entity_id() == self.rename_field.entity_id() {
            self.rename_value = written;
        } else if field.entity_id() == self.search_field.entity_id() {
            self.search_query = written;
            self.multi_selection = None;
        } else if field.entity_id() == self.quick_open_field.entity_id() {
            self.quick_open_query_changed(written, cx);
        }
        window.refresh();
        cx.notify();
        true
    }

    pub fn active_tab(&self) -> Option<&DocumentTab> {
        self.tabs.iter().find(|t| t.id == self.active_tab_id)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut DocumentTab> {
        let global = self.settings.view_mode;
        let tab = self.tabs.iter_mut().find(|t| t.id == self.active_tab_id)?;
        tab.set_view_mode(tab.file_type.effective_view_mode(global));
        Some(tab)
    }

    /// The active tab ignores the global view mode (code and plain text).
    pub(super) fn view_locked_raw(&self) -> bool {
        self.active_tab()
            .is_some_and(|tab| tab.file_type.forces_raw())
    }

    /// The view mode the active tab renders and edits in. Code and plain-text
    /// tabs are always raw; the global Markdown setting only applies to the rest.
    pub fn effective_view_mode(&self) -> ViewMode {
        let global = self.settings.view_mode;
        self.active_tab()
            .map_or(global, |tab| tab.file_type.effective_view_mode(global))
    }

    /// Activate the next (`delta` = 1) or previous (-1) tab, wrapping around.
    pub(super) fn cycle_tab(&mut self, delta: isize) {
        let len = self.tabs.len() as isize;
        if len < 2 {
            return;
        }
        let cur = self
            .tabs
            .iter()
            .position(|t| t.id == self.active_tab_id)
            .unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(len) as usize;
        let next_id = self.tabs[next].id.clone();
        self.activate_tab(next_id);
        self.sync_selection_to_active_tab();
        self.refresh_find();
    }

    pub fn handle_new_tab(&mut self) {
        let new_id = self.tab_ids.alloc();
        let number = new_id.trim_start_matches("tab-");
        let title = format!("Untitled-{number}.md");
        let tab = DocumentTab::new(new_id.clone(), title, String::new(), None, None);
        self.tabs.push(tab);
        self.activate_tab(new_id);
        // The hits belong to the note left behind.
        self.refresh_find();
    }

    pub fn handle_close_tab(&mut self, id: String) {
        // Its Ctrl+S is still writing: close once the write has landed, so a
        // failed write leaves the note (and its text) open.
        if self.saves_in_flight.contains(&id) {
            self.close_after_save.insert(id);
            return;
        }
        let snaps: Vec<TabSnap<'_>> = self
            .tabs
            .iter()
            .map(|tab| TabSnap {
                id: tab.id.as_str(),
                modified: tab.is_modified,
            })
            .collect();
        let plan = plan_close(&snaps, &id);
        match plan {
            ClosePlan::KeepLast => {}
            ClosePlan::Prompt => self.show_prompt(Prompt::CloseTab { id }),
            ClosePlan::Close { next_active } => self.remove_tab(&id, next_active),
        }
    }

    pub fn handle_save(&mut self, cx: &mut Context<Self>) {
        let id = self.active_tab_id.clone();
        if self.tabs.iter().any(|t| t.id == id && t.deferred_load) {
            return;
        }
        // Untitled quick notes (Ctrl+T) and the speed test's note are named
        // at save time.
        if self.saves_by_naming(&id) {
            self.begin_save_naming(&id, cx);
            return;
        }
        if self.start_async_save(&id, cx) {
            return;
        }
        self.save_now(&id, cx);
    }

    pub fn handle_open_file(&mut self, cx: &mut Context<Self>) {
        if let Some(message) = file_dialog_error() {
            self.show_error(message);
            return;
        }
        let Some(path) = pick_open_file() else {
            return;
        };
        self.open_path(path, cx);
    }

    /// Open a file as a tab (or switch to it when it is already open).
    pub fn open_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let path = self.open_name_of(path);
        let name = path
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled.md".into());
        if is_pdf_path(&path) {
            let paths: Vec<Option<&Path>> = self
                .tabs
                .iter()
                .map(|tab| tab.file_path.as_deref())
                .collect();
            if let Some(index) = tab_index_for_path(&paths, &path) {
                let id = self.tabs[index].id.clone();
                self.activate_tab(id);
                self.show_pdf_modal = true;
                self.prompt_selected_ix = 0;
                return;
            }
            self.open_pdf_in_background(name, path, cx);
        } else {
            self.read_note_then(path.clone(), cx, move |this, result, cx| {
                match result {
                    Ok(loaded) => this.open_loaded_note(name, loaded, Some(path), None),
                    Err(err) => this.show_error(err),
                }
                cx.notify();
            });
        }
    }

    /// The path a tab has this file open under, when that is another name for
    /// it (a symlink, or other letter case), so it isn't opened twice.
    fn open_name_of(&self, path: PathBuf) -> PathBuf {
        let open = || self.tabs.iter().filter_map(|tab| tab.file_path.as_deref());
        if open().any(|tab| tab == path) {
            return path;
        }
        // An unreachable network share would block here, so those are skipped.
        let same = open().find(|tab| {
            !is_network_path(&tab.to_string_lossy())
                && same_file::is_same_file(tab, &path).unwrap_or(false)
        });
        same.map(Path::to_path_buf).unwrap_or(path)
    }

    /// Extract a PDF's text off the UI thread, then open it as a read-only
    /// tab. One PDF is extracted at a time; the others wait their turn.
    fn open_pdf_in_background(&mut self, name: String, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(opening) = &self.pdf_opening {
            let message = if *opening == path {
                format!("Still opening {name}…")
            } else {
                format!("{name} will open after the PDF before it")
            };
            if *opening != path && !self.pdf_queue.contains(&path) {
                self.pdf_queue.push_back(path);
            }
            self.show_toast(message, cx);
            return;
        }
        self.pdf_opening = Some(path.clone());
        self.show_toast(format!("Opening {name}…"), cx);
        let started = PdfOpenStart {
            tab_id: self.active_tab_id.clone(),
            toast_epoch: self.toast_epoch,
        };
        let task = cx.background_executor().spawn({
            let path = path.clone();
            async move { extract_text_from_pdf(&path) }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.finish_pdf_open(name, path, result, &started, cx);
                // One that is open by now starts no read of its own.
                while this.pdf_opening.is_none() {
                    let Some(next) = this.pdf_queue.pop_front() else {
                        break;
                    };
                    this.open_path(next, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Show a PDF whose text extraction just finished. The progress toast
    /// goes only if no other toast replaced it, and the PDF takes over the
    /// window only if the user is still on the tab they opened it from.
    pub(super) fn finish_pdf_open(
        &mut self,
        name: String,
        path: PathBuf,
        result: Result<(String, usize), String>,
        started: &PdfOpenStart,
        cx: &mut Context<Self>,
    ) {
        self.pdf_opening = None;
        if self.toast_epoch == started.toast_epoch {
            self.saved_toast = None;
        }
        let (extracted_md, pages) = match result {
            Ok(extracted) => extracted,
            Err(err) => {
                self.show_error(format!("Couldn't open PDF: {err}"));
                return;
            }
        };
        let still_there = self.active_tab_id == started.tab_id;
        let paths: Vec<Option<&Path>> = self
            .tabs
            .iter()
            .map(|tab| tab.file_path.as_deref())
            .collect();
        let existing = tab_index_for_path(&paths, &path);
        let opened_new = existing.is_none();
        let id = if let Some(index) = existing {
            self.tabs[index].id.clone()
        } else {
            let new_id = self.tab_ids.alloc();
            let mut tab =
                DocumentTab::new(new_id.clone(), name.clone(), extracted_md, Some(path), None);
            tab.file_type = FileType::Pdf;
            tab.pdf_page_count = Some(pages);
            self.tabs.push(tab);
            new_id
        };
        if still_there {
            self.activate_tab(id);
            self.show_pdf_modal = true;
            self.prompt_selected_ix = 0;
        } else if opened_new {
            self.show_toast(format!("Opened {name} in a new tab"), cx);
        }
    }

    pub fn handle_export(&mut self, format: &'static str, cx: &mut Context<Self>) {
        if let Some(message) = file_dialog_error() {
            self.show_error(message);
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.deferred_load {
            return;
        }
        // Unsupported formats fail before the file dialog opens.
        if !matches!(format, "html" | "md" | "markdown" | "txt" | "text") {
            self.show_error(format!("Unsupported export format: {format}"));
            return;
        }
        let title = tab.title.clone();
        let base_dir = tab
            .file_path
            .as_deref()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf);
        // Images anywhere in the open workspace are embedded; outside it,
        // only those in the note's own folder.
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let scope = export_scope(
            base_dir.as_deref(),
            &self.workspace.folder_path,
            home.as_deref(),
        );
        let stem = export_stem(&tab.title);
        let ext = match format {
            "markdown" => "md",
            "text" => "txt",
            other => other,
        };
        let default_name = format!("{stem}.{ext}");
        let Some(dest) = pick_save_file(&default_name, ext) else {
            return;
        };
        let content = tab.content.clone();
        // Embedding images reads and encodes files: keep that off the UI thread.
        let task = cx.background_executor().spawn({
            let dest = dest.clone();
            async move {
                let body = render_export(
                    format,
                    &title,
                    &content,
                    base_dir.as_deref(),
                    scope.as_deref(),
                )?;
                atomic_save(&dest, &body).map_err(|err| format!("Couldn't export: {err}"))
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => this.show_toast(
                        format!(
                            "Exported to {}",
                            dest.file_name().unwrap_or_default().to_string_lossy()
                        ),
                        cx,
                    ),
                    Err(err) => this.show_file_error(err),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn handle_open_pdf_export_modal(&mut self, cx: &mut Context<Self>) {
        if let Some(message) = file_dialog_error() {
            self.show_error(message);
            cx.notify();
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.deferred_load {
            return;
        }
        if self.pdf_exporting {
            self.show_toast("Still exporting a PDF…", cx);
            return;
        }
        self.open_menu = None;
        self.menu_selected_ix = None;
        self.menu_open_submenu_ix = None;
        self.show_pdf_export_modal = true;
        self.prompt_selected_ix = 0;
        cx.notify();
    }

    pub fn handle_update_pdf_export_settings(
        &mut self,
        next: crate::model::PdfExportSettings,
        cx: &mut Context<Self>,
    ) {
        if self.settings.pdf_export != next {
            self.settings.pdf_export = next;
            self.save_settings();
            cx.notify();
        }
    }

    pub fn handle_confirm_pdf_export(&mut self, cx: &mut Context<Self>) {
        self.show_pdf_export_modal = false;
        if let Some(message) = file_dialog_error() {
            self.show_error(message);
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.deferred_load {
            return;
        }
        if self.pdf_exporting {
            self.show_toast("Still exporting a PDF…", cx);
            return;
        }
        let title = tab.title.clone();
        let file_type = tab.file_type;
        let base_dir = tab
            .file_path
            .as_deref()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf);
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let scope = export_scope(
            base_dir.as_deref(),
            &self.workspace.folder_path,
            home.as_deref(),
        );
        let stem = export_stem(&title);
        let default_name = format!("{stem}.pdf");
        let Some(dest) = pick_save_file(&default_name, "pdf") else {
            return;
        };
        let content = tab.content.clone();

        let pdf_settings = self.settings.pdf_export;
        self.pdf_exporting = true;
        let export_toast_epoch = {
            self.show_toast("Exporting PDF…", cx);
            self.toast_epoch
        };

        let task = cx.background_executor().spawn({
            let dest = dest.clone();
            async move {
                let output = crate::markdown::export_to_pdf(
                    &title,
                    &content,
                    file_type,
                    pdf_settings,
                    base_dir.as_deref(),
                    scope.as_deref(),
                )?;
                crate::services::fs_service::atomic_save_bytes(&dest, &output.bytes)
                    .map_err(|err| format!("Couldn't export PDF: {err}"))?;
                Ok::<bool, String>(output.truncated)
            }
        });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.pdf_exporting = false;
                if this.toast_epoch == export_toast_epoch {
                    this.saved_toast = None;
                }
                match result {
                    Ok(truncated) => {
                        let name = dest.file_name().unwrap_or_default().to_string_lossy();
                        let msg = if truncated {
                            format!("Exported to {name} (capped at 2,000 pages)")
                        } else {
                            format!("Exported to {name}")
                        };
                        this.show_toast(msg, cx);
                        if pdf_settings.open_after_export {
                            cx.open_with_system(&dest);
                        }
                    }
                    Err(err) => this.show_file_error(err),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn handle_format_cmd(&mut self, cmd: &'static str, _cx: &mut App) {
        self.dispatch_editor_input(EditorInput::Format(cmd));
    }

    pub fn handle_insert_table(&mut self, _cx: &mut App) {
        if self.open_menu == Some(MenuId::Table) {
            self.open_menu = None;
            self.menu_selected_ix = None;
            self.menu_open_submenu_ix = None;
        } else {
            self.open_menu = Some(MenuId::Table);
            self.menu_selected_ix = None;
            self.menu_open_submenu_ix = None;
        }
    }

    pub fn handle_insert_table_size(&mut self, cols: usize, rows: usize, _cx: &mut App) {
        if self.block_table_drag_edit() {
            return;
        }
        if let Some(tab) = self.active_tab_mut() {
            tab.insert_table_with_size(cols, rows);
        }
        self.refresh_find();
    }

    pub fn handle_table_edit_action(&mut self, action: &'static str, _cx: &mut App) {
        if self.block_table_drag_edit() {
            return;
        }
        let anchor = self.table_action_anchor.take();
        if let Some(tab) = self.active_tab_mut() {
            match action {
                "row_above" => {
                    if let Some(pos) = anchor {
                        let _ = tab.apply_table_op_at(pos, TableOp::InsertRowAbove);
                    } else {
                        tab.table_add_row_above();
                    }
                }
                "row_below" => {
                    if let Some(pos) = anchor {
                        let _ = tab.apply_table_op_at(pos, TableOp::InsertRowBelow);
                    } else {
                        tab.table_add_row_below();
                    }
                }
                "col_left" => {
                    if let Some(pos) = anchor {
                        let _ = tab.apply_table_op_at(pos, TableOp::InsertColLeft);
                    } else {
                        tab.table_add_col_left();
                    }
                }
                "col_right" => {
                    if let Some(pos) = anchor {
                        let _ = tab.apply_table_op_at(pos, TableOp::InsertColRight);
                    } else {
                        tab.table_add_col_right();
                    }
                }
                "align_left" => {
                    if let Some(pos) = anchor {
                        let _ =
                            tab.apply_table_op_at(pos, TableOp::SetAlign(TableColumnAlign::Left));
                    } else {
                        tab.table_align_column(TableColumnAlign::Left);
                    }
                }
                "align_center" => {
                    if let Some(pos) = anchor {
                        let _ =
                            tab.apply_table_op_at(pos, TableOp::SetAlign(TableColumnAlign::Center));
                    } else {
                        tab.table_align_column(TableColumnAlign::Center);
                    }
                }
                "align_right" => {
                    if let Some(pos) = anchor {
                        let _ =
                            tab.apply_table_op_at(pos, TableOp::SetAlign(TableColumnAlign::Right));
                    } else {
                        tab.table_align_column(TableColumnAlign::Right);
                    }
                }
                "delete_row" => {
                    if let Some(pos) = anchor {
                        let _ = tab.apply_table_op_at(pos, TableOp::DeleteRow);
                    } else {
                        tab.table_delete_row();
                    }
                }
                "delete_col" => {
                    if let Some(pos) = anchor {
                        let _ = tab.apply_table_op_at(pos, TableOp::DeleteCol);
                    } else {
                        tab.table_delete_col();
                    }
                }
                "delete_table" => {
                    if let Some(pos) = anchor {
                        tab.table_delete_table_at(pos);
                    } else {
                        tab.table_delete_table();
                    }
                }
                _ => {}
            }
        }
        self.retarget_table_hover();
        self.refresh_find();
    }

    pub(super) fn retarget_table_hover(&mut self) {
        // The geometry under the pointer changes with the edit; the next move
        // relights whichever control it lands on.
        self.table_hot = None;
        if self.effective_view_mode() != ViewMode::Wysiwyg {
            self.table_hover = None;
            return;
        }
        let Some(hover) = self.table_hover.clone() else {
            return;
        };
        // The cached parse is the one the next frame draws, so this costs no
        // extra parse per keystroke.
        let next = self
            .tabs
            .iter_mut()
            .find(|t| t.id == self.active_tab_id)
            .and_then(|tab| {
                tab.file_type
                    .supports_markdown_features()
                    .then(|| retarget_hover(&tab.parsed(), &tab.content, &hover))
                    .flatten()
            });
        self.table_hover = next;
    }

    /// Open the floating Link Editor popover for the `[label](url)` link under
    /// the caret (WYSIWYG mode only). Returns `true` if a link was found.
    pub fn open_link_editor_at_caret(&mut self, cx: &mut App) -> bool {
        if self.input_blocked()
            || self.field_owns_keys
            || self.effective_view_mode() != ViewMode::Wysiwyg
        {
            return false;
        }
        let found = self.active_tab_mut().and_then(|tab| {
            if tab.is_read_only() || tab.deferred_load {
                return None;
            }
            let sel = tab.selection_range();
            let link = tab.editable_link_at(sel.start)?;
            if sel.end > link.full_range.end {
                return None;
            }
            Some((tab.id.clone(), tab.revision, link))
        });
        let Some((tab_id, revision, link)) = found else {
            return false;
        };
        let label = link.label.clone();
        let url = link.url.clone();
        self.link_label_field
            .update(cx, |field, _| field.set_text(label.clone()));
        self.link_url_field
            .update(cx, |field, _| field.set_text(url.clone()));
        self.link_editor = Some(LinkEditorState {
            tab_id,
            revision,
            full_range: link.full_range,
            label,
            url,
        });
        self.pending_link_focus = Some(TextInput::LinkUrl);
        self.dismiss_editor_context_menu();
        true
    }

    pub fn close_link_editor(&mut self) {
        self.link_editor = None;
        self.pending_link_focus = None;
        if matches!(self.field_focus, TextInput::LinkLabel | TextInput::LinkUrl) {
            self.field_focus = TextInput::Editor;
            self.field_owns_keys = false;
            self.applied_focus = None;
        }
    }

    pub fn commit_link_editor(&mut self, _cx: &mut App) {
        let Some(state) = self.link_editor.take() else {
            return;
        };
        self.pending_link_focus = None;
        if matches!(self.field_focus, TextInput::LinkLabel | TextInput::LinkUrl) {
            self.field_focus = TextInput::Editor;
            self.field_owns_keys = false;
            self.applied_focus = None;
        }
        let mut applied = false;
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == state.tab_id) {
            if tab.revision == state.revision {
                applied = tab.update_link(state.full_range, &state.label, &state.url);
            }
        }
        if applied {
            self.refresh_find();
        }
    }

    pub fn unlink_link_editor(&mut self, _cx: &mut App) {
        let Some(state) = self.link_editor.take() else {
            return;
        };
        self.pending_link_focus = None;
        if matches!(self.field_focus, TextInput::LinkLabel | TextInput::LinkUrl) {
            self.field_focus = TextInput::Editor;
            self.field_owns_keys = false;
            self.applied_focus = None;
        }
        let mut applied = false;
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == state.tab_id) {
            if tab.revision == state.revision {
                applied = tab.update_link(state.full_range, &state.label, "");
            }
        }
        if applied {
            self.refresh_find();
        }
    }

    pub fn unlink_at_caret(&mut self) {
        self.close_link_editor();
        let applied = if let Some(tab) = self.active_tab_mut() {
            let offset = tab.selection_range().start;
            if let Some(link) = tab.editable_link_at(offset) {
                tab.update_link(link.full_range, &link.label, "")
            } else {
                false
            }
        } else {
            false
        };
        if applied {
            self.refresh_find();
        }
    }

    pub fn handle_insert_link(&mut self, cx: &mut App) {
        if self.effective_view_mode() == ViewMode::Wysiwyg && self.open_link_editor_at_caret(cx) {
            return;
        }
        // A URL on the clipboard becomes the link's destination.
        let url = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .and_then(|text| clipboard_http_url(&text));
        let had_clipboard_url = url.is_some();
        if let Some(tab) = self.active_tab_mut() {
            tab.link_url_hint = url;
        }
        self.handle_format_cmd("link", cx);
        if let Some(tab) = self.active_tab_mut() {
            tab.link_url_hint = None;
        }
        if !had_clipboard_url && self.effective_view_mode() == ViewMode::Wysiwyg {
            self.open_link_editor_at_caret(cx);
        }
    }

    pub fn handle_toggle_show_code_files(&mut self) {
        self.settings.show_code_files = !self.settings.show_code_files;
        self.save_settings();
        self.request_rescan();
    }

    pub fn handle_toggle_sidebar(&mut self) {
        self.show_sidebar = !self.show_sidebar;
        self.settings.show_sidebar = self.show_sidebar;
        self.save_settings();
        if !self.show_sidebar {
            // Hand input back to the editor; the sidebar can no longer take it.
            self.sidebar_keyboard = false;
            if self.field_focus == TextInput::Search {
                self.field_focus = TextInput::Editor;
                self.field_owns_keys = false;
            }
            self.applied_focus = None;
        }
    }

    pub fn handle_toggle_zen(&mut self) {
        self.zen_mode = !self.zen_mode;
        if self.zen_mode {
            self.zen_notice = true;
        }
    }

    pub fn handle_exit_zen(&mut self) {
        self.zen_mode = false;
        self.zen_notice = false;
    }

    pub fn handle_zoom_in(&mut self, cx: &mut Context<Self>) {
        let next = (self.settings.zoom_level + 10).min(200);
        if next != self.settings.zoom_level {
            self.settings.zoom_level = next;
            self.save_settings();
        }
        self.flash_zoom(cx);
    }

    pub fn handle_zoom_out(&mut self, cx: &mut Context<Self>) {
        let next = self.settings.zoom_level.saturating_sub(10).max(50);
        if next != self.settings.zoom_level {
            self.settings.zoom_level = next;
            self.save_settings();
        }
        self.flash_zoom(cx);
    }

    pub fn handle_reset_zoom(&mut self, cx: &mut Context<Self>) {
        if self.settings.zoom_level != 100 {
            self.settings.zoom_level = 100;
            self.save_settings();
        }
        self.flash_zoom(cx);
    }

    fn apply_view_mode(&mut self, mode: ViewMode) {
        if self.view_locked_raw() {
            return;
        }
        self.reset_editor_transient_state();
        self.outline_cache = None;
        self.settings.view_mode = mode;
        if let Some(tab) = self.active_tab_mut() {
            match mode {
                ViewMode::Wysiwyg => tab.snap_wysiwyg_table_delimiter(),
                ViewMode::Raw => tab.release_parse_cache(),
            }
        }
        self.save_settings();
    }

    pub fn handle_toggle_mode(&mut self) {
        let next = self.settings.view_mode.toggle();
        self.apply_view_mode(next);
    }

    pub fn handle_save_as(&mut self, cx: &mut Context<Self>) {
        if self.active_tab().is_some_and(|tab| tab.deferred_load) {
            self.show_error("This note is still loading.");
            return;
        }
        // Its older text could land on the file written here.
        if self.saves_in_flight.contains(&self.active_tab_id) {
            self.show_error("Still saving this note. Try again in a moment.");
            return;
        }
        if let Some(message) = file_dialog_error() {
            self.show_error(message);
            return;
        }
        let suggested_name = if let Some(tab) = self.active_tab() {
            if tab.file_type == FileType::Pdf {
                // Only its text can be saved.
                Path::new(&tab.title)
                    .with_extension("md")
                    .to_string_lossy()
                    .into_owned()
            } else if tab.title.contains('.') {
                tab.title.clone()
            } else {
                format!("{}.md", tab.title)
            }
        } else {
            "Untitled.md".to_string()
        };
        if let Some(path) = pick_save_file(&suggested_name, "md") {
            self.save_active_as(path, cx);
        }
    }

    /// Write the active note to `path`, chosen in the Save As dialog, and
    /// make that its file.
    pub(super) fn save_active_as(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if is_pdf_path(&path) {
            self.show_error("Save As writes text, not PDFs. Use Export for a PDF.");
            return;
        }
        let paths: Vec<Option<&Path>> = self
            .tabs
            .iter()
            .map(|tab| tab.file_path.as_deref())
            .collect();
        let active = self
            .tabs
            .iter()
            .position(|tab| tab.id == self.active_tab_id)
            .unwrap_or(0);
        if path_owned_by_other_tab(&paths, active, &path) {
            self.show_error("That path is already open in another tab.");
            return;
        }
        let id = self.active_tab_id.clone();
        // Links written in an untitled note point from the workspace folder.
        let relinks = self.relinks_for_save(&id, &path);
        let content = self.file_text_with(&id, &relinks);
        match atomic_save(&path, &content) {
            Ok(()) => {
                self.take_relinks(&id, &relinks);
                self.links.note_saved(&path);
                let mut type_changed = false;
                if let Some(tab) = self.active_tab_mut() {
                    tab.file_path = Some(path.clone());
                    if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                        tab.title = name.to_string();
                    }
                    type_changed = tab.set_file_type(FileType::from_filename(&tab.title));
                    tab.is_modified = false;
                    let version = tab.compute_disk_version();
                    tab.disk_version = Some(version);
                    let title = tab.title.clone();
                    self.show_toast(format!("Saved {title}"), cx);
                }
                if type_changed {
                    self.refresh_find();
                }
                // A speed test note saved elsewhere leaves its run folder
                // unused: delete it now, not at the next tab close.
                self.sweep_speed_note();
                self.rescan_workspace();
            }
            Err(err) => self.show_file_error(format!("Couldn't save {}: {err}", path.display())),
        }
    }

    /// New folder goes inside the selected folder, else at the workspace root.
    pub fn handle_new_folder(&mut self, cx: &mut Context<Self>) {
        let parent = match &self.selected_target {
            Some(SidebarTarget::Folder(id)) => Some(id.clone()),
            _ => None,
        };
        self.begin_create(parent, true, cx);
    }

    /// Start inline creation of a note or folder in the sidebar tree.
    /// Nothing is written to disk until the name is committed with Enter.
    pub fn begin_create(
        &mut self,
        parent: Option<String>,
        is_folder: bool,
        cx: &mut Context<Self>,
    ) {
        // The inline editor lives in the sidebar tree — make sure it's visible
        // when creation is triggered from the menu bar or Ctrl+N.
        if !self.show_sidebar {
            self.show_sidebar = true;
        }
        if let Some(pid) = &parent {
            if let Some(folder) = self
                .workspace
                .folders
                .iter_mut()
                .find(|f| f.id.as_ref() == pid.as_str())
            {
                folder.is_open = true;
            }
        }
        self.sidebar_menu = None;
        self.create_draft = Some(SidebarCreate { parent, is_folder });
        self.pending_create_focus = true;
        let preset = if is_folder {
            "New Folder"
        } else {
            "Untitled.md"
        };
        self.create_field.update(cx, |field, _cx| {
            field.set_text(preset);
        });
        cx.notify();
    }

    pub fn cancel_create(&mut self, cx: &mut Context<Self>) {
        self.create_draft = None;
        self.field_owns_keys = false;
        self.applied_focus = None;
        cx.notify();
    }

    /// Commit the inline create editor. On failure the editor stays open so
    /// the name can be fixed; an empty name cancels creation.
    ///
    /// `raw` is the text captured by the field before submit — it must not
    /// be re-read from the field here, which would re-entrantly borrow it.
    pub(super) fn commit_create(&mut self, raw: String, cx: &mut Context<Self>) {
        let Some(draft) = self.create_draft.take() else {
            return;
        };
        let raw = raw.trim().to_string();
        if raw.is_empty() {
            self.cancel_create(cx);
            return;
        }
        let result = if draft.is_folder {
            self.create_folder(draft.parent.clone(), raw)
        } else {
            self.create_note(draft.parent.clone(), raw)
        };
        if let Err(err) = result {
            self.create_draft = Some(draft);
            self.show_file_error(err);
        }
        cx.notify();
    }

    pub fn handle_toggle_word_wrap(&mut self) {
        self.settings.word_wrap = !self.settings.word_wrap;
        self.save_settings();
    }

    pub fn handle_set_content_alignment(&mut self, alignment: ContentAlignment) {
        if self.view_locked_raw() {
            return;
        }
        self.settings.content_alignment = alignment;
        self.save_settings();
    }

    pub fn handle_toggle_line_numbers(&mut self) {
        if self.view_locked_raw() {
            return;
        }
        self.settings.show_line_numbers = !self.settings.show_line_numbers;
        self.save_settings();
    }

    pub fn handle_toggle_outline(&mut self) {
        // A card opened by clicking is closed by the shortcut first; the
        // pinned setting only changes when no click-opened card is showing.
        if self.outline_open {
            self.outline_open = false;
            self.outline_hover = false;
            return;
        }
        self.settings.outline_pinned = !self.settings.outline_pinned;
        self.save_settings();
    }

    pub fn handle_set_view_mode(&mut self, mode: ViewMode) {
        self.apply_view_mode(mode);
    }

    pub fn handle_set_theme(&mut self, theme: ThemeMode) {
        self.settings.theme = theme;
        self.save_settings();
    }

    pub fn handle_set_font_size(&mut self, size: f32) {
        self.settings.base_font_size = size;
        self.save_settings();
    }

    /// Clipboard item for the active selection. Other apps get the text as
    /// the WYSIWYG view shows it; the Markdown source rides along as metadata
    /// so a paste back into a Markdown tab keeps the formatting.
    pub(super) fn selection_clipboard_item(&mut self) -> Option<ClipboardItem> {
        let tab = self.active_tab_mut()?;
        let markdown = tab.selected_markdown_for_clipboard();
        if markdown.is_empty() {
            return None;
        }
        let visible = tab.selected_visible_text();
        Some(clipboard_item(visible, markdown))
    }

    pub fn handle_cut(&mut self, cx: &mut App) {
        // A prompt or the quick-open pop-up is in front of the note: the
        // keys must not change the note behind it.
        if self.input_blocked()
            || self.block_table_drag_edit()
            || self.active_tab().is_some_and(|tab| tab.deferred_load)
        {
            return;
        }
        let Some(item) = self.selection_clipboard_item() else {
            return;
        };
        cx.write_to_clipboard(item);
        if self.active_tab().is_some_and(|tab| tab.is_read_only()) {
            self.show_error("PDF files are read-only.");
            return;
        }
        self.close_link_editor();
        let mode = self.effective_view_mode();
        if let Some(tab) = self.active_tab_mut() {
            if !tab.cut_selected_picture() {
                let range = tab.selection_range();
                if mode == ViewMode::Wysiwyg {
                    tab.delete_wysiwyg_selection(range);
                } else {
                    tab.edit_removing(range);
                }
            }
        }
        self.refresh_find();
    }

    pub fn handle_copy(&mut self, cx: &mut App) {
        if let Some(item) = self.selection_clipboard_item() {
            cx.write_to_clipboard(item);
        }
    }

    pub fn handle_paste(&mut self, cx: &mut Context<Self>) {
        // As for cut: nothing goes into the note behind a pop-up (a pasted
        // image would also write a file).
        if self.input_blocked()
            || self.block_table_drag_edit()
            || self.active_tab().is_some_and(|tab| tab.deferred_load)
        {
            return;
        }
        if let Some(item) = cx.read_from_clipboard() {
            // A picture with no text goes into the note's assets folder.
            if let Some(image) = clipboard_image(&item) {
                if self.paste_clipboard_image(image, unix_now(), cx) {
                    self.close_link_editor();
                    return;
                }
            }
            // A copy from a Markdown tab carries its source as metadata.
            let into_markdown = self
                .active_tab()
                .is_some_and(|tab| tab.file_type == FileType::Markdown);
            if let Some(text) = paste_text(&item, into_markdown) {
                if self.active_tab().is_some_and(|tab| tab.is_read_only()) {
                    self.show_error("PDF files are read-only.");
                    return;
                }
                self.close_link_editor();
                let mode = self.effective_view_mode();
                if let Some(tab) = self.active_tab_mut() {
                    let range = tab.selection_range();
                    // At a picture the text goes on its own line.
                    match tab.picture_target(&range) {
                        Some(target) => {
                            let text = tab.paste_with_note_breaks(&text, target.start);
                            let nl = tab.line_break(target.start);
                            let before = tab
                                .picture_block_at(target.start)
                                .is_some_and(|block| block.start == target.start);
                            let own = note_assets::own_lines_with(
                                &tab.content,
                                target.clone(),
                                &text,
                                nl,
                            );
                            tab.edit(target.clone(), &own);
                            if before {
                                // Pasted above the picture: the caret ends the text.
                                tab.place(target.start + text.len(), false);
                            }
                        }
                        None => tab.paste_text_in_mode(range, &text, mode),
                    }
                }
                self.refresh_find();
            }
        }
    }

    pub fn handle_select_all(&mut self) {
        if self.input_blocked() {
            return;
        }
        if let Some(tab) = self.active_tab_mut() {
            tab.select_all();
        }
    }
}

/// What was on screen when a PDF started opening.
pub(super) struct PdfOpenStart {
    pub(super) tab_id: String,
    pub(super) toast_epoch: u64,
}

/// The folder whose images an HTML export may embed: the workspace when the
/// note is inside it, but never a workspace as broad as the home folder or a
/// drive root, where it would reach unrelated pictures.
fn export_scope(note_dir: Option<&Path>, workspace: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let broad = workspace.parent().is_none() || home.is_some_and(|h| h == workspace);
    (!broad && note_dir.is_some_and(|dir| dir.starts_with(workspace)))
        .then(|| workspace.to_path_buf())
}

#[cfg(test)]
mod export_scope_tests {
    use super::*;
    // `use super::*` brings in gpui's `test` attribute; pin the std one.
    use ::core::prelude::v1::test as std_test;

    #[std_test]
    fn the_workspace_widens_the_scope_unless_it_is_home_or_a_root() {
        let note = Path::new("/home/me/proj/notes");
        let ws = Path::new("/home/me/proj");
        assert_eq!(
            export_scope(Some(note), ws, Some(Path::new("/home/me"))),
            Some(ws.to_path_buf())
        );
        assert_eq!(
            export_scope(
                Some(note),
                Path::new("/home/me"),
                Some(Path::new("/home/me"))
            ),
            None
        );
        assert_eq!(export_scope(Some(note), Path::new("/"), None), None);
        assert_eq!(export_scope(Some(Path::new("/elsewhere")), ws, None), None);
        assert_eq!(export_scope(None, ws, None), None);
    }
}
