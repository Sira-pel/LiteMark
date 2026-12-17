//! Keeping drafts of unsaved notes, and recovering them after a crash.
//! The files themselves are handled by [`crate::services::drafts`].

use super::*;
use crate::services::drafts::{
    copy_title, decide, load_drafts, new_draft_id, remove_draft, DraftSnapshot, DraftWriter,
    Recovery,
};
use std::collections::HashMap;
use std::time::Instant;

/// How long typing must pause before drafts are written.
const DRAFT_SAVE_DELAY: Duration = Duration::from_millis(1500);
/// During long stretches of typing without a pause, drafts are still
/// written at least this often.
const DRAFT_SAVE_MAX_WAIT: Duration = Duration::from_secs(5);

/// The draft kept for one tab.
struct DraftTrack {
    draft_id: String,
    /// What was last sent to the writer.
    written: Option<Written>,
}

/// The state of a tab a draft was written from. The disk version is part of
/// it: a save that lands after the draft was written changes the file the
/// draft is based on, and the draft is written again with the new base.
type Written = (u64, Option<PathBuf>, String, Option<DiskVersion>);

/// Draft bookkeeping for the window.
pub(crate) struct DraftState {
    writer: DraftWriter,
    dir: Option<PathBuf>,
    /// Tab id to its draft.
    tracks: HashMap<String, DraftTrack>,
    /// What the tabs looked like on the last frame, to notice edits.
    seen: u64,
    /// When the tabs last changed, and when they first changed since the
    /// last draft write.
    changed_at: Option<Instant>,
    dirty_since: Option<Instant>,
    /// A delayed draft write is scheduled.
    save_pending: bool,
    /// A failed write was reported already (once per run is enough).
    error_shown: bool,
    /// The window is closing and its drafts were removed: write no more,
    /// or a timer firing during teardown would bring discarded edits back.
    closed: bool,
}

impl DraftState {
    /// Drafts kept in `dir`; with `None` (tests) nothing touches the disk.
    pub(crate) fn new(dir: Option<PathBuf>) -> Self {
        Self {
            writer: DraftWriter::spawn(dir.clone()),
            dir,
            tracks: HashMap::new(),
            seen: 0,
            changed_at: None,
            dirty_since: None,
            save_pending: false,
            error_shown: false,
            closed: false,
        }
    }
}

/// A tab whose text exists only in memory and so needs a draft.
fn needs_draft(tab: &DocumentTab) -> bool {
    tab.is_modified
        && !tab.deferred_load
        && tab.file_type != FileType::Pdf
        && !tab
            .file_path
            .as_deref()
            .is_some_and(crate::speed_test::is_test_note)
}

impl LiteMarkApp {
    /// Called every frame: notice edits, renames and closed tabs, and
    /// schedule a draft write for a moment after they stop.
    pub(super) fn note_draft_changes(&mut self, cx: &mut Context<Self>) {
        use std::hash::{Hash, Hasher};
        if self.drafts.closed {
            return;
        }
        // Only tabs that keep a draft count. A tab leaving this set (saved,
        // discarded, closed) changes the hash too, so its draft is removed;
        // what `sync_drafts` does to its own bookkeeping doesn't, so a sync
        // never schedules another, empty one.
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for tab in &self.tabs {
            let in_flight = self.saves_in_flight.contains(&tab.id);
            if needs_draft(tab) || in_flight {
                tab.id.hash(&mut hasher);
                tab.revision.hash(&mut hasher);
                tab.is_modified.hash(&mut hasher);
                tab.file_path.hash(&mut hasher);
                tab.title.hash(&mut hasher);
                tab.disk_version
                    .as_ref()
                    .map(|v| (v.len, v.content_hash))
                    .hash(&mut hasher);
                in_flight.hash(&mut hasher);
            }
        }
        let sig = hasher.finish();
        if sig == self.drafts.seen {
            return;
        }
        self.drafts.seen = sig;
        let now = Instant::now();
        self.drafts.changed_at = Some(now);
        self.drafts.dirty_since.get_or_insert(now);
        if self.drafts.save_pending {
            return;
        }
        self.drafts.save_pending = true;
        cx.spawn(async move |this, cx| {
            let mut wait = DRAFT_SAVE_DELAY;
            loop {
                cx.background_executor().timer(wait).await;
                let next = this.update(cx, |this, cx| this.draft_timer_tick(cx));
                match next {
                    Ok(Some(more)) => wait = more,
                    _ => break,
                }
            }
        })
        .detach();
    }

    /// The draft timer fired: write now, or say how much longer to wait.
    fn draft_timer_tick(&mut self, cx: &mut Context<Self>) -> Option<Duration> {
        let now = Instant::now();
        let quiet = self
            .drafts
            .changed_at
            .map_or(DRAFT_SAVE_DELAY, |at| now.duration_since(at));
        let waited = self
            .drafts
            .dirty_since
            .map_or(DRAFT_SAVE_MAX_WAIT, |at| now.duration_since(at));
        if quiet < DRAFT_SAVE_DELAY && waited < DRAFT_SAVE_MAX_WAIT {
            let left = (DRAFT_SAVE_DELAY - quiet).min(DRAFT_SAVE_MAX_WAIT - waited);
            return Some(left.max(Duration::from_millis(50)));
        }
        self.drafts.save_pending = false;
        self.drafts.dirty_since = None;
        self.sync_drafts(cx);
        None
    }

    /// Bring the drafts on disk in line with the tabs: write the ones whose
    /// text, file or title changed, and remove those of notes that were
    /// saved, discarded or closed. A note still being written keeps its
    /// draft until the write lands, in case it fails.
    pub(super) fn sync_drafts(&mut self, cx: &mut Context<Self>) {
        if self.drafts.closed {
            return;
        }
        let drafts = &mut self.drafts;
        for tab in self.tabs.iter().filter(|tab| needs_draft(tab)) {
            let track = drafts
                .tracks
                .entry(tab.id.clone())
                .or_insert_with(|| DraftTrack {
                    draft_id: new_draft_id(),
                    written: None,
                });
            let current = (
                tab.revision,
                tab.file_path.clone(),
                tab.title.clone(),
                tab.disk_version.clone(),
            );
            if track.written.as_ref() == Some(&current) {
                continue;
            }
            drafts.writer.write(
                &track.draft_id,
                DraftSnapshot {
                    title: tab.title.clone(),
                    path: tab.file_path.clone(),
                    text: tab.content.clone(),
                    has_bom: tab.has_bom,
                    disk_version: tab.disk_version.clone(),
                },
            );
            track.written = Some(current);
        }
        let tabs = &self.tabs;
        let in_flight = &self.saves_in_flight;
        let writer = &drafts.writer;
        drafts.tracks.retain(|id, track| {
            let keep = tabs
                .iter()
                .find(|tab| &tab.id == id)
                .is_some_and(|tab| needs_draft(tab) || in_flight.contains(id));
            if !keep {
                writer.remove(&track.draft_id);
            }
            keep
        });
        self.report_draft_error(cx);
    }

    fn report_draft_error(&mut self, cx: &mut Context<Self>) {
        let Some(err) = self.drafts.writer.take_error() else {
            return;
        };
        if !self.drafts.error_shown {
            self.drafts.error_shown = true;
            self.show_toast(format!("Couldn't back up unsaved changes: {err}"), cx);
        }
    }

    /// The window is closing for good: every note was saved or the user
    /// chose to discard the rest, so no draft is needed any more.
    pub(super) fn remove_drafts_for_exit(&mut self) {
        self.drafts.closed = true;
        for (_, track) in self.drafts.tracks.drain() {
            self.drafts.writer.remove(&track.draft_id);
        }
        self.drafts.writer.flush();
    }

    /// Reopen the drafts left by a run that ended without closing its
    /// window (a crash, a kill, a power cut). Each comes back as an unsaved
    /// tab: in its own note when that file is as the draft found it,
    /// otherwise as a separate untitled copy, so a file changed elsewhere is
    /// never overwritten. Returns how many notes were recovered.
    pub(super) fn recover_drafts(&mut self) -> usize {
        let Some(dir) = self.drafts.dir.clone() else {
            return 0;
        };
        let mut first: Option<String> = None;
        let mut count = 0;
        for (draft_id, record) in load_drafts(&dir) {
            let disk = record.path.as_ref().and_then(|p| std::fs::read(p).ok());
            let mut recovery = decide(&record, disk.as_deref());
            // Two drafts for one file: only the first goes into the note.
            let existing = record.path.as_ref().and_then(|path| {
                self.tabs
                    .iter()
                    .position(|tab| tab.file_path.as_deref() == Some(path.as_path()))
            });
            if recovery == Recovery::Restore && existing.is_some_and(|ix| self.tabs[ix].is_modified)
            {
                recovery = Recovery::Copy;
            }
            if recovery == Recovery::Drop {
                let _ = remove_draft(&dir, &draft_id);
                continue;
            }
            let copy_name = (recovery == Recovery::Copy).then(|| copy_title(&record));
            let title = record.title;
            let path = record.path;
            let loaded = LoadedNote::from_parts(record.text, record.has_bom);
            let id = match recovery {
                Recovery::Drop => unreachable!(),
                Recovery::Restore => {
                    let path = path.unwrap_or_default();
                    let ix = match existing {
                        Some(ix) => {
                            self.tabs[ix].reload_loaded(loaded);
                            ix
                        }
                        None => {
                            let id = self.tab_ids.alloc();
                            self.tabs.push(DocumentTab::from_loaded(
                                id,
                                title,
                                loaded,
                                Some(path),
                                None,
                            ));
                            self.tabs.len() - 1
                        }
                    };
                    let tab = &mut self.tabs[ix];
                    tab.disk_version = disk.as_deref().map(DiskVersion::from_bytes);
                    tab.is_modified = true;
                    tab.id.clone()
                }
                Recovery::Copy => {
                    let id = self.tab_ids.alloc();
                    let mut tab = DocumentTab::from_loaded(
                        id.clone(),
                        copy_name.unwrap_or(title),
                        loaded,
                        None,
                        None,
                    );
                    tab.disk_version = None;
                    tab.is_modified = true;
                    self.tabs.push(tab);
                    id
                }
            };
            // Keep using the same draft file, so a crash before the next
            // write still finds it.
            self.drafts.tracks.insert(
                id.clone(),
                DraftTrack {
                    draft_id,
                    written: None,
                },
            );
            first.get_or_insert(id);
            count += 1;
        }
        if let Some(first) = first {
            self.refresh_workspace_ids();
            self.activate_tab(first);
            self.multi_selection = None;
            self.sync_selection_to_active_tab();
            self.refresh_find();
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::drafts::{write_draft, DraftBase, DraftRecord};
    use ::core::prelude::v1::test as std_test;
    use gpui::TestAppContext;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("litemark-app-drafts-{name}-{}", new_draft_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn record(title: &str, path: Option<PathBuf>, text: &str, base: Option<&[u8]>) -> DraftRecord {
        DraftRecord {
            format: 1,
            title: title.into(),
            path,
            text: text.into(),
            has_bom: false,
            base: base.map(DraftBase::of),
            saved_at: 1,
        }
    }

    #[std_test]
    fn recovery_restores_copies_and_drops() {
        let dir = temp_dir("recover");
        let drafts_dir = dir.join("drafts");
        let same = dir.join("same.md");
        let changed = dir.join("changed.md");
        let saved = dir.join("saved.md");
        std::fs::write(&same, "original").unwrap();
        std::fs::write(&changed, "edited elsewhere").unwrap();
        std::fs::write(&saved, "final").unwrap();
        let drafts = [
            (
                "a",
                record("same.md", Some(same.clone()), "mine", Some(b"original")),
            ),
            (
                "b",
                record(
                    "changed.md",
                    Some(changed.clone()),
                    "mine too",
                    Some(b"original"),
                ),
            ),
            (
                "c",
                record("saved.md", Some(saved.clone()), "final", Some(b"older")),
            ),
            ("d", record("Untitled-7.md", None, "scratch", None)),
        ];
        for (id, rec) in &drafts {
            write_draft(&drafts_dir, id, rec).unwrap();
        }

        let mut cx = TestAppContext::single();
        let (app, cx) = cx.add_window_view(|_w, cx| {
            let mut app = LiteMarkApp::test_new("", cx);
            app.drafts = DraftState::new(Some(drafts_dir.clone()));
            app
        });
        let count = app.update(cx, |app, _| app.recover_drafts());
        assert_eq!(count, 3);

        app.update(cx, |app, _| {
            let by_title = |title: &str| app.tabs.iter().find(|t| t.title == title).unwrap();
            let restored = by_title("same.md");
            assert_eq!(restored.content, "mine");
            assert_eq!(restored.file_path.as_deref(), Some(same.as_path()));
            assert!(restored.is_modified);

            let copy = by_title("changed (recovered).md");
            assert_eq!(copy.content, "mine too");
            assert_eq!(copy.file_path, None);
            assert!(copy.is_modified);

            let untitled = by_title("Untitled-7.md");
            assert_eq!(untitled.content, "scratch");
            assert!(untitled.is_modified);

            assert!(app.tabs.iter().all(|t| t.title != "saved.md"));
        });
        // The files themselves are untouched; the saved draft is gone.
        assert_eq!(
            std::fs::read_to_string(&changed).unwrap(),
            "edited elsewhere"
        );
        assert_eq!(std::fs::read_to_string(&same).unwrap(), "original");
        assert!(!drafts_dir.join("c.json").exists());
        assert!(drafts_dir.join("a.json").exists());

        // Saving or closing everything, then exiting, leaves no drafts.
        app.update(cx, |app, _| app.remove_drafts_for_exit());
        assert!(load_drafts(&drafts_dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[std_test]
    fn drafts_follow_edits_and_go_away_when_saved() {
        let dir = temp_dir("follow");
        let drafts_dir = dir.join("drafts");
        let mut cx = TestAppContext::single();
        let (app, cx) = cx.add_window_view(|_w, cx| {
            let mut app = LiteMarkApp::test_new("hello", cx);
            app.drafts = DraftState::new(Some(drafts_dir.clone()));
            app
        });
        app.update(cx, |app, cx| {
            let tab = app.active_tab_mut().unwrap();
            tab.content.push_str(" world");
            tab.revision += 1;
            tab.is_modified = true;
            app.sync_drafts(cx);
            app.drafts.writer.flush();
        });
        let written = load_drafts(&drafts_dir);
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].1.text, "hello world");

        app.update(cx, |app, cx| {
            app.active_tab_mut().unwrap().is_modified = false;
            app.sync_drafts(cx);
            app.drafts.writer.flush();
        });
        assert!(load_drafts(&drafts_dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[std_test]
    fn an_edit_is_written_after_typing_pauses() {
        let dir = temp_dir("timer");
        let drafts_dir = dir.join("drafts");
        let mut cx = TestAppContext::single();
        let (app, cx) = cx.add_window_view(|_w, cx| {
            let mut app = LiteMarkApp::test_new("hello", cx);
            app.drafts = DraftState::new(Some(drafts_dir.clone()));
            app
        });
        app.update(cx, |app, cx| {
            let tab = app.active_tab_mut().unwrap();
            tab.content.push('!');
            tab.revision += 1;
            tab.is_modified = true;
            app.note_draft_changes(cx);
        });
        // Nothing is written while typing may still continue.
        cx.run_until_parked();
        app.update(cx, |app, _| app.drafts.writer.flush());
        assert!(load_drafts(&drafts_dir).is_empty());

        // The pause is measured on the real clock, the timer on the test one.
        std::thread::sleep(DRAFT_SAVE_DELAY + Duration::from_millis(100));
        cx.executor().advance_clock(DRAFT_SAVE_DELAY * 2);
        cx.run_until_parked();
        app.update(cx, |app, _| app.drafts.writer.flush());
        let written = load_drafts(&drafts_dir);
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].1.text, "hello!");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[std_test]
    fn review_fixes_hold() {
        let dir = temp_dir("review");
        let drafts_dir = dir.join("drafts");
        let mut cx = TestAppContext::single();
        let (app, cx) = cx.add_window_view(|_w, cx| {
            let mut app = LiteMarkApp::test_new("hello", cx);
            app.drafts = DraftState::new(Some(drafts_dir.clone()));
            app
        });
        app.update(cx, |app, cx| {
            let tab = app.active_tab_mut().unwrap();
            tab.revision += 1;
            tab.is_modified = true;
            app.sync_drafts(cx);
            app.drafts.writer.flush();
        });
        let first_draft = load_drafts(&drafts_dir)[0].1.clone();

        // A save landing after the draft (new disk version, same text)
        // writes the draft again, with the new base.
        let rewritten = app.update(cx, |app, cx| {
            let tab = app.active_tab_mut().unwrap();
            tab.disk_version = Some(DiskVersion::from_bytes(b"saved meanwhile"));
            let track = &app.drafts.tracks[&app.active_tab_id];
            let before = track.written.clone();
            app.sync_drafts(cx);
            app.drafts.writer.flush();
            before != app.drafts.tracks[&app.active_tab_id].written
        });
        assert!(rewritten);
        assert_eq!(load_drafts(&drafts_dir)[0].1.text, first_draft.text);

        // A sync leaves the change signature alone: no empty timer follows.
        app.update(cx, |app, cx| {
            app.note_draft_changes(cx);
            app.drafts.save_pending = false;
            app.sync_drafts(cx);
            app.note_draft_changes(cx);
            assert!(!app.drafts.save_pending);
        });

        // After the exit cleanup, nothing writes a draft again, even though
        // the discarded tab is still marked modified.
        app.update(cx, |app, cx| {
            app.remove_drafts_for_exit();
            let tab = app.active_tab_mut().unwrap();
            tab.revision += 1;
            app.note_draft_changes(cx);
            assert!(!app.drafts.save_pending);
            app.sync_drafts(cx);
            app.drafts.writer.flush();
        });
        assert!(load_drafts(&drafts_dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[std_test]
    fn speed_test_note_does_not_need_draft() {
        let dir = temp_dir("speed-note");
        let drafts_dir = dir.join("drafts");
        let run_dir = crate::speed_test::create_run_dir(&dir).unwrap();
        let test_note_path = crate::speed_test::note_path_in(&run_dir);
        let normal_path = dir.join("notes.md");

        let mut test_tab = DocumentTab::new(
            "speed-1".into(),
            "LiteMark speed test.md".into(),
            "# Speed".into(),
            Some(test_note_path.clone()),
            None,
        );
        test_tab.is_modified = true;
        assert!(!needs_draft(&test_tab));

        let mut normal_tab = DocumentTab::new(
            "normal-1".into(),
            "notes.md".into(),
            "# Normal".into(),
            Some(normal_path),
            None,
        );
        normal_tab.is_modified = true;
        assert!(needs_draft(&normal_tab));

        // Even when modified and synced, a speed-test tab writes no draft file.
        let mut cx = TestAppContext::single();
        let (app, cx) = cx.add_window_view(|_w, cx| {
            let mut app = LiteMarkApp::test_new("# Speed", cx);
            app.drafts = DraftState::new(Some(drafts_dir.clone()));
            app
        });
        app.update(cx, |app, cx| {
            let tab = app.active_tab_mut().unwrap();
            tab.file_path = Some(test_note_path);
            tab.revision += 1;
            tab.is_modified = true;
            app.sync_drafts(cx);
            app.drafts.writer.flush();
        });
        assert!(load_drafts(&drafts_dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
