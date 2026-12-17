//! The built-in speed test, app side: the scripted tour, the corner overlay
//! and the results card. The note, the meter and the results text are in
//! [`crate::speed_test`].
//!
//! The tour runs inside `render`: each frame takes one step (open, one
//! scroll position, one view switch, one outline jump, the search, one
//! typed character) at the start of the frame, and the overlay's paint, the
//! last thing in the window to paint, stops the clock. So a time is what the
//! user waits for: the step until the frame that shows it is painted,
//! including any extra frame the step needs (an outline jump scrolls after
//! its first paint). With no test and no overlay, `speed_probe` is `None`
//! and render pays one `Option` check.

use super::*;
use crate::speed_test::{
    self as bench, generate_note, FrameMeter, Memory, SpeedResults, SystemInfo, NOTE_SEED,
    OUTLINE_JUMPS, SCROLL_FRAMES, SEARCH_WORD, STEPS, TYPED_CHARS,
};
use std::time::Instant;

/// The overlay reads memory from the OS at most this often.
const MEMORY_EVERY: Duration = Duration::from_millis(500);
/// Characters typed during the test, in turn.
const TYPED_TEXT: &str = "The quick speed test types these words at the end of the note. ";
/// Longest wait for the note to be written and then opened before the test
/// gives up.
const OPEN_LIMIT: Duration = Duration::from_secs(30);
/// Longest wait for any other step to show.
const STEP_LIMIT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Measure {
    Open,
    ScrollFrame,
    ViewSwitch,
    OutlineJump,
    Search,
    Typing,
    /// A step whose time isn't reported, such as moving the caret to the end.
    Untimed,
}

impl Measure {
    fn label(self) -> Option<&'static str> {
        match self {
            Measure::Open => Some(STEPS[1]),
            Measure::ScrollFrame => Some(STEPS[2]),
            Measure::ViewSwitch => Some(STEPS[3]),
            Measure::OutlineJump => Some(STEPS[4]),
            Measure::Search => Some(STEPS[5]),
            Measure::Typing => Some(STEPS[6]),
            Measure::Untimed => None,
        }
    }

    fn time_limit(self) -> Option<Duration> {
        match self {
            Measure::Open => Some(OPEN_LIMIT),
            Measure::Untimed => None,
            _ => Some(STEP_LIMIT),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    measure: Measure,
    started: Instant,
    /// The step shows in the frame being built: its paint stops the clock.
    ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Generating,
    Opening {
        requested: Instant,
    },
    Scrolling {
        frame: usize,
    },
    Switching {
        done: usize,
    },
    Outline {
        targets: Vec<usize>,
        next: usize,
    },
    /// The find bar's term, whether it showed and its Match Case, to put
    /// back after the timed search.
    Searching {
        term: String,
        shown: bool,
        case: bool,
    },
    SearchCleanup {
        term: String,
        shown: bool,
        case: bool,
    },
    ToEnd,
    Typing(SpeedTyping),
    Finished,
}

/// The tour appends one ASCII character per frame. Never undo across an
/// intervening edit or merge the first character into the user's undo group.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SpeedTyping {
    tab_id: String,
    revision: u64,
    original_len: usize,
    was_modified: bool,
    typed: usize,
}

impl SpeedTyping {
    fn start(tab: &mut DocumentTab) -> Self {
        tab.place(tab.content.len(), false);
        tab.seal_history();
        Self {
            tab_id: tab.id.clone(),
            revision: tab.revision,
            original_len: tab.content.len(),
            was_modified: tab.is_modified,
            typed: 0,
        }
    }

    fn uninterrupted(&self, tab: &DocumentTab) -> bool {
        let end = self.original_len + self.typed;
        tab.id == self.tab_id
            && tab.revision == self.revision.wrapping_add(self.typed as u64)
            && tab.content.len() == end
            && tab.selection_range() == (end..end)
            && tab.marked_range.is_none()
            && tab.is_modified == (self.was_modified || self.typed > 0)
    }

    fn undo(&self, tab: &mut DocumentTab) -> bool {
        if !self.uninterrupted(tab) {
            return false;
        }
        while tab.content.len() > self.original_len {
            if !tab.undo() {
                return false;
            }
        }
        if tab.content.len() != self.original_len {
            return false;
        }
        tab.is_modified = self.was_modified;
        true
    }
}

impl Step {
    fn label(&self) -> &'static str {
        match self {
            Step::Generating => STEPS[0],
            Step::Opening { .. } => STEPS[1],
            Step::Scrolling { .. } => STEPS[2],
            Step::Switching { .. } => STEPS[3],
            Step::Outline { .. } => STEPS[4],
            Step::Searching { .. } | Step::SearchCleanup { .. } => STEPS[5],
            Step::ToEnd | Step::Typing(_) => STEPS[6],
            Step::Finished => "Done",
        }
    }

    /// How long the step may go without progress before the test stops.
    fn time_limit(&self) -> Duration {
        match self {
            Step::Generating | Step::Opening { .. } => OPEN_LIMIT,
            _ => STEP_LIMIT,
        }
    }
}

/// A running tour.
#[derive(Debug)]
pub(crate) struct Tour {
    step: Step,
    started: Instant,
    /// When the tour last moved on: a step taken or the note written. A tour
    /// that waits past its step's limit stops instead of hanging.
    progress_at: Instant,
    results: SpeedResults,
    /// Empty until the note is written, then the note in its run folder.
    note_path: PathBuf,
    /// The note's size on disk, to tell when it has loaded.
    note_len: usize,
    /// Print the results and quit (`--speed-test`).
    from_command_line: bool,
    /// Which run this is, so a late write from a cancelled run is ignored.
    run: u64,
    /// The view mode before the test switched it, put back at the end.
    view_mode_before: ViewMode,
}

/// The meter, and the tour when one runs. Shared with the overlay's paint.
#[derive(Debug, Default)]
pub(crate) struct SpeedProbe {
    meter: FrameMeter,
    pending: Option<Pending>,
    tour: Option<Tour>,
    /// The user turned the overlay on in the menu; it stays after a test.
    overlay_by_hand: bool,
    memory: Option<Memory>,
    memory_read_at: Option<Instant>,
}

impl SpeedProbe {
    /// Label of the step currently in flight: the pending measurement if one
    /// is waiting to paint, otherwise the tour's current step.
    fn active_step_label(&self) -> Option<&'static str> {
        let tour = self.tour.as_ref()?;
        Some(
            self.pending
                .and_then(|p| p.measure.label())
                .unwrap_or_else(|| tour.step.label()),
        )
    }

    /// How long the step currently in flight may wait before timing out.
    fn active_time_limit(&self) -> Option<Duration> {
        let tour = self.tour.as_ref()?;
        Some(
            self.pending
                .and_then(|p| p.measure.time_limit())
                .unwrap_or_else(|| tour.step.time_limit()),
        )
    }

    /// The overlay finished painting: the frame is done.
    fn frame_painted(&mut self, now: Instant) {
        let work = self.meter.end(now);
        let Some(pending) = self.pending.filter(|p| p.ready) else {
            return;
        };
        self.pending = None;
        let Some(tour) = self.tour.as_mut() else {
            return;
        };
        tour.progress_at = now;
        let waited = now.saturating_duration_since(pending.started);
        let r = &mut tour.results;
        match pending.measure {
            Measure::Open => r.open = Some(waited),
            Measure::ScrollFrame => r.scroll_frames.push(work.unwrap_or(waited)),
            Measure::ViewSwitch => r.view_switches.push(waited),
            Measure::OutlineJump => r.outline_jumps.push(waited),
            Measure::Search => r.search = Some(waited),
            Measure::Typing => r.typing.push(waited),
            Measure::Untimed => {}
        }
    }

    #[cfg(test)]
    pub(crate) fn meter_latest(&self) -> Option<Duration> {
        self.meter.latest()
    }

    fn memory(&mut self, now: Instant) -> Option<Memory> {
        let stale = self
            .memory_read_at
            .is_none_or(|at| now.saturating_duration_since(at) >= MEMORY_EVERY);
        if stale {
            self.memory = bench::memory();
            self.memory_read_at = Some(now);
        }
        self.memory
    }
}

/// What the results card shows.
#[derive(Debug, Clone)]
pub(crate) struct SpeedReport {
    pub results: SpeedResults,
    pub text: SharedString,
    pub copied: bool,
}

impl LiteMarkApp {
    /// Settings → Run speed test, or `--speed-test`. Running it while a test
    /// runs cancels that one (even a stuck one) and starts afresh.
    pub(crate) fn start_speed_test(&mut self, from_command_line: bool, cx: &mut Context<Self>) {
        if self.speed_tour_running() {
            self.end_speed_test();
        }
        self.open_menu = None;
        self.speed_report = None;
        self.speed_runs += 1;
        let run = self.speed_runs;
        let probe = self
            .speed_probe
            .get_or_insert_with(|| Rc::new(RefCell::new(SpeedProbe::default())))
            .clone();
        let started = Instant::now();
        probe.borrow_mut().tour = Some(Tour {
            step: Step::Generating,
            started,
            progress_at: started,
            results: SpeedResults::default(),
            note_path: PathBuf::new(),
            note_len: 0,
            from_command_line,
            run,
            view_mode_before: self.settings.view_mode,
        });
        // Build and write the note off the UI thread, in a new private
        // folder of its own.
        let target = self.speed_note_bytes;
        let base = self.speed_note_base.clone();
        let task = cx.background_executor().spawn(async move {
            let began = Instant::now();
            let (note, shape) = generate_note(NOTE_SEED, target);
            let generated = began.elapsed();
            let dir = bench::create_run_dir(&base)?;
            let path = bench::note_path_in(&dir);
            match bench::write_new_note(&path, note.as_bytes()) {
                Ok(()) => Ok((dir, path, shape, generated)),
                Err(err) => {
                    // Creation may have failed because the file already existed.
                    let _ = std::fs::remove_dir(&dir);
                    Err(err)
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let written: std::io::Result<_> = task.await;
            this.update(cx, |this, cx| {
                let current = this.speed_probe.clone().filter(|probe| {
                    probe
                        .borrow()
                        .tour
                        .as_ref()
                        .is_some_and(|tour| tour.run == run)
                });
                let Some(probe) = current else {
                    // The run was cancelled meanwhile: drop its note.
                    if let Ok((dir, ..)) = written {
                        remove_test_note_dirs(vec![dir]);
                    }
                    return;
                };
                match written {
                    Ok((dir, path, shape, generated)) => {
                        {
                            let mut probe = probe.borrow_mut();
                            let Some(tour) = probe.tour.as_mut() else {
                                return;
                            };
                            tour.results.note = Some(shape);
                            tour.results.generate = Some(generated);
                            tour.note_len = shape.bytes;
                            tour.note_path = path.clone();
                            let now = Instant::now();
                            tour.progress_at = now;
                            tour.step = Step::Opening { requested: now };
                        }
                        this.speed_note_dirs.push(dir);
                        this.open_speed_note(run, path, cx);
                    }
                    Err(err) => {
                        this.fail_speed_test(
                            format!("The speed test couldn't write its note: {err}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            })
        })
        .detach();
        cx.notify();
    }

    fn is_speed_run_active(&self, run: u64) -> bool {
        self.speed_probe
            .as_ref()
            .is_some_and(|p| p.borrow().tour.as_ref().is_some_and(|t| t.run == run))
    }

    /// Reads the generated speed-test note (using the same sync/async path as
    /// `open_path`) and guards completion with `run` so a cancelled or
    /// restarted test drops stale loads cleanly instead of opening zombie tabs
    /// or showing spurious errors.
    fn open_speed_note(&mut self, run: u64, path: PathBuf, cx: &mut Context<Self>) {
        let name = path
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or("Untitled.md")
            .to_string();
        self.read_note_then(path.clone(), cx, move |this, result, cx| {
            this.finish_speed_note_open(run, name, path, result, cx);
            cx.notify();
        });
    }

    fn finish_speed_note_open(
        &mut self,
        run: u64,
        name: String,
        path: PathBuf,
        result: Result<LoadedNote, String>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_speed_run_active(run) {
            self.sweep_speed_note();
            return;
        }
        match result {
            Ok(loaded) => self.open_loaded_note(name, loaded, Some(path), None),
            Err(err) => {
                self.fail_speed_test(format!("The speed test couldn't open its note: {err}"), cx);
            }
        }
    }

    /// Settings → Show speed overlay.
    pub(crate) fn toggle_speed_overlay(&mut self, cx: &mut Context<Self>) {
        self.open_menu = None;
        let on = self.speed_overlay_on();
        match &self.speed_probe {
            Some(probe) if probe.borrow().tour.is_some() => {
                probe.borrow_mut().overlay_by_hand = !on;
            }
            Some(_) => self.speed_probe = None,
            None => {
                let probe = SpeedProbe {
                    overlay_by_hand: true,
                    ..SpeedProbe::default()
                };
                self.speed_probe = Some(Rc::new(RefCell::new(probe)));
            }
        }
        cx.notify();
    }

    pub(crate) fn speed_overlay_on(&self) -> bool {
        self.speed_probe
            .as_ref()
            .is_some_and(|p| p.borrow().overlay_by_hand)
    }

    fn speed_tour_running(&self) -> bool {
        self.speed_probe
            .as_ref()
            .is_some_and(|p| p.borrow().tour.is_some())
    }

    /// Ends the tour, if one runs: the overlay goes unless it was turned on
    /// by hand, partial typing and find state are restored, and the view mode
    /// the test switched is put back.
    fn end_speed_test(&mut self) -> Option<Tour> {
        let (tour, keep) = match &self.speed_probe {
            Some(p) => {
                let mut p = p.borrow_mut();
                p.pending = None;
                (p.tour.take(), p.overlay_by_hand)
            }
            None => (None, false),
        };
        if !keep {
            self.speed_probe = None;
        }
        if let Some(tour) = &tour {
            match &tour.step {
                Step::Typing(typing) => {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == typing.tab_id) {
                        typing.undo(tab);
                    }
                    self.refresh_find();
                }
                Step::SearchCleanup { term, shown, case } => {
                    self.find_term = term.clone();
                    self.show_find_replace = *shown;
                    self.match_case = *case;
                    self.find_hits_key = None;
                    self.refresh_find();
                }
                _ => {}
            }
            self.restore_view_mode(tour.view_mode_before);
            self.sweep_speed_note();
        }
        tour
    }

    /// Puts the view mode back as it was before the test, saving it only if
    /// it changed, so the user's settings end as they started.
    fn restore_view_mode(&mut self, before: ViewMode) {
        if self.settings.view_mode == before {
            return;
        }
        if self.view_locked_raw() {
            self.settings.view_mode = before;
            self.outline_cache = None;
            self.save_settings();
        } else {
            self.handle_toggle_mode();
        }
    }

    /// Stops the test with an error; from the command line, says why and
    /// quits with a failure.
    fn fail_speed_test(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        let message = message.into();
        let from_command_line = self
            .end_speed_test()
            .is_some_and(|tour| tour.from_command_line);
        if from_command_line {
            eprintln!("litemark: {message}");
            self.quit_command_line(1, cx);
            return;
        }
        self.show_error(message);
        cx.notify();
    }

    /// Esc while the test runs: stop it. Returns whether one was running.
    pub(super) fn cancel_speed_test(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tour) = self.end_speed_test() else {
            return false;
        };
        if tour.from_command_line {
            eprintln!("litemark: the speed test was cancelled");
            self.quit_command_line(1, cx);
        } else {
            self.show_toast("Speed test cancelled", cx);
        }
        cx.notify();
        true
    }

    /// The end of `litemark --speed-test`: delete the note and quit with
    /// `code` (0 when every step reported a time).
    fn quit_command_line(&mut self, code: i32, cx: &mut Context<Self>) {
        for dir in std::mem::take(&mut self.speed_note_dirs) {
            bench::remove_note_dir(&dir);
        }
        use std::io::Write as _;
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        self.speed_exit_code = Some(code);
        // gpui's quit always ends the process with 0 (on macOS it never
        // returns to `main`), so a failure exits here. Nothing of the
        // user's is unsaved: this window writes nothing.
        #[cfg(not(test))]
        if code != 0 {
            std::process::exit(code);
        }
        cx.quit();
    }

    /// The window is closing: delete every test note now.
    pub(super) fn remove_speed_notes_for_exit(&mut self) {
        for dir in std::mem::take(&mut self.speed_note_dirs) {
            bench::remove_note_dir(&dir);
        }
    }

    /// Tests: make the tour look stuck for `by`.
    #[cfg(test)]
    pub(crate) fn backdate_speed_tour(&self, by: Duration) {
        if let Some(probe) = &self.speed_probe {
            if let Some(tour) = probe.borrow_mut().tour.as_mut() {
                tour.progress_at = tour.progress_at.checked_sub(by).unwrap_or(tour.progress_at);
            }
        }
    }

    /// Start of every frame while the probe exists: start the frame's clock
    /// and take the tour's next step.
    pub(super) fn speed_probe_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(probe) = self.speed_probe.clone() else {
            return;
        };
        probe.borrow_mut().meter.begin(Instant::now());
        if probe.borrow().tour.is_none() {
            return;
        }
        self.speed_tour_step(&probe, window, cx);
        // Keep frames coming until the tour ends.
        if probe.borrow().tour.is_some() {
            window.request_animation_frame();
        }
    }

    fn speed_tour_step(
        &mut self,
        probe: &Rc<RefCell<SpeedProbe>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A step that never shows (the note can't be read, a scroll that
        // never lays out) stops the test instead of hanging it.
        let now = Instant::now();
        let stalled = {
            let state = probe.borrow();
            state.tour.as_ref().and_then(|tour| {
                let limit = state.active_time_limit()?;
                let label = state.active_step_label()?;
                (now.saturating_duration_since(tour.progress_at) > limit)
                    .then_some((label, limit.as_secs()))
            })
        };
        if let Some((label, secs)) = stalled {
            self.fail_speed_test(
                format!("The speed test stopped: \"{label}\" took longer than {secs} s."),
                cx,
            );
            return;
        }
        // A step waits for the frame that shows it.
        let waiting = probe.borrow().pending;
        if let Some(pending) = waiting {
            if !pending.ready && self.speed_step_shows(pending.measure, probe) {
                if let Some(p) = probe.borrow_mut().pending.as_mut() {
                    p.ready = true;
                }
            }
            return;
        }
        let step = match probe.borrow().tour.as_ref() {
            Some(tour) => tour.step.clone(),
            None => return,
        };
        // Every step after the note opens acts on the active tab: if the
        // user closed the note or switched tabs, stop rather than scroll or
        // type in another note.
        // (A large note becomes the active tab only once it has been read.)
        let opened = !matches!(step, Step::Generating | Step::Opening { .. });
        if opened && !self.speed_note_is_active(probe) {
            self.fail_speed_test(
                "The speed test stopped because its note was closed or another tab was opened.",
                cx,
            );
            return;
        }
        let mut next = step.clone();
        let mut pending: Option<(Measure, Instant)> = None;
        match step {
            Step::Generating => {}
            Step::Opening { requested } => {
                // `open_speed_note` may have read the note off the UI thread;
                // the clock started when it was asked to open.
                pending = Some((Measure::Open, requested));
                next = Step::Scrolling { frame: 0 };
            }
            Step::Scrolling { frame } => {
                let max = self.editor_scroll.max_offset().height;
                if frame == 0 {
                    self.pending_scroll = None;
                    self.editor_scroll.set_offset(point(px(0.0), px(0.0)));
                    pending = Some((Measure::Untimed, now));
                    next = Step::Scrolling { frame: 1 };
                } else if max <= px(0.0) {
                    // Not laid out yet: wait a frame.
                } else if frame <= SCROLL_FRAMES {
                    let y = max * (frame as f32 / SCROLL_FRAMES as f32);
                    self.editor_scroll.set_offset(point(px(0.0), -y));
                    pending = Some((Measure::ScrollFrame, now));
                    next = Step::Scrolling { frame: frame + 1 };
                } else {
                    next = Step::Switching { done: 0 };
                }
            }
            Step::Switching { done } => {
                if done < 2 && !self.view_locked_raw() {
                    self.handle_toggle_mode();
                    pending = Some((Measure::ViewSwitch, now));
                    next = Step::Switching { done: done + 1 };
                } else {
                    // Headings spread from near the top to near the end.
                    let headings = self.outline_headings();
                    let jumps = OUTLINE_JUMPS.min(headings.len());
                    let targets = (0..jumps)
                        .map(|i| headings[headings.len() * (2 * i + 1) / (2 * jumps)].offset())
                        .collect();
                    next = Step::Outline { targets, next: 0 };
                }
            }
            Step::Outline { targets, next: ix } => {
                if let Some(&offset) = targets.get(ix) {
                    self.jump_to_heading(offset);
                    pending = Some((Measure::OutlineJump, now));
                    next = Step::Outline {
                        targets,
                        next: ix + 1,
                    };
                } else {
                    next = Step::Searching {
                        term: std::mem::take(&mut self.find_term),
                        shown: self.show_find_replace,
                        case: self.match_case,
                    };
                    if let Step::Searching { term, .. } = &next {
                        self.find_term = term.clone();
                    }
                }
            }
            Step::Searching { term, shown, case } => {
                self.find_term = SEARCH_WORD.to_string();
                self.show_find_replace = true;
                // Every run searches the same way, whatever the user's
                // Match Case, so hit counts and times compare.
                self.match_case = false;
                self.find_hits_key = None;
                self.find_index = None;
                self.refresh_find();
                self.find_next();
                let hits = self.find_hits.len();
                if let Some(tour) = probe.borrow_mut().tour.as_mut() {
                    tour.results.search_hits = hits;
                }
                pending = Some((Measure::Search, now));
                next = Step::SearchCleanup { term, shown, case };
            }
            Step::SearchCleanup { term, shown, case } => {
                self.find_term = term;
                self.show_find_replace = shown;
                self.match_case = case;
                self.find_hits_key = None;
                self.refresh_find();
                self.field_focus = TextInput::Editor;
                self.field_owns_keys = false;
                self.applied_focus = None;
                next = Step::ToEnd;
            }
            Step::ToEnd => {
                let Some(tab) = self.active_tab_mut() else {
                    return;
                };
                next = Step::Typing(SpeedTyping::start(tab));
                self.scroll_caret_to_top();
                pending = Some((Measure::Untimed, now));
            }
            Step::Typing(mut typing) => {
                let interrupted = "The speed test stopped because typing was interrupted.";
                if typing.typed < TYPED_CHARS {
                    if !self
                        .active_tab()
                        .is_some_and(|tab| typing.uninterrupted(tab))
                        || self.input_blocked()
                        || self.text_field_focused(window, cx)
                        || self.line_field_for_focus().is_some()
                    {
                        self.fail_speed_test(interrupted, cx);
                        return;
                    }
                    let at = typing.typed % TYPED_TEXT.len();
                    self.replace_text_in_range(None, &TYPED_TEXT[at..at + 1], window, cx);
                    typing.typed += 1;
                    // A blocked input must not leave a slot for a user's next
                    // keystroke to be counted (and later undone) by the tour.
                    if !self
                        .active_tab()
                        .is_some_and(|tab| typing.uninterrupted(tab))
                    {
                        self.fail_speed_test(interrupted, cx);
                        return;
                    }
                    pending = Some((Measure::Typing, now));
                    next = Step::Typing(typing);
                } else if self.active_tab_mut().is_some_and(|tab| typing.undo(tab)) {
                    // The undo shrank the note behind the find bar's back.
                    self.find_hits_key = None;
                    self.refresh_find();
                    next = Step::Finished;
                } else {
                    self.fail_speed_test(interrupted, cx);
                    return;
                }
            }
            Step::Finished => {
                self.finish_speed_test(cx);
                return;
            }
        }
        {
            let mut state = probe.borrow_mut();
            if let Some(tour) = state.tour.as_mut() {
                if pending.is_some() || next != tour.step {
                    tour.progress_at = now;
                }
                tour.step = next;
            }
            if let Some((measure, started)) = pending {
                state.pending = Some(Pending {
                    measure,
                    started,
                    ready: false,
                });
            }
        }
        // The step just taken may already show in this frame.
        if let Some((measure, _)) = pending {
            if self.speed_step_shows(measure, probe) {
                if let Some(p) = probe.borrow_mut().pending.as_mut() {
                    p.ready = true;
                }
            }
        }
    }

    /// Whether the frame being built shows the step: the note has loaded,
    /// or a jump has finished scrolling.
    fn speed_step_shows(&self, measure: Measure, probe: &Rc<RefCell<SpeedProbe>>) -> bool {
        match measure {
            Measure::Open => {
                let (path, len) = match probe.borrow().tour.as_ref() {
                    Some(tour) => (tour.note_path.clone(), tour.note_len),
                    None => return true,
                };
                self.active_tab().is_some_and(|tab| {
                    !tab.deferred_load
                        && tab.file_path.as_deref() == Some(path.as_path())
                        && tab.content.len() == len
                })
            }
            Measure::ScrollFrame | Measure::ViewSwitch | Measure::Typing => true,
            Measure::OutlineJump | Measure::Search | Measure::Untimed => {
                self.pending_scroll.is_none()
            }
        }
    }

    fn speed_note_is_active(&self, probe: &Rc<RefCell<SpeedProbe>>) -> bool {
        let probe = probe.borrow();
        let Some(tour) = probe.tour.as_ref() else {
            return false;
        };
        self.active_tab()
            .and_then(|tab| tab.file_path.as_deref())
            .is_some_and(|path| path == tour.note_path)
    }

    fn finish_speed_test(&mut self, cx: &mut Context<Self>) {
        let Some(mut tour) = self.end_speed_test() else {
            return;
        };
        tour.results.peak_memory = bench::memory().map(|m| m.peak);
        tour.results.total = Some(tour.started.elapsed());
        let text = tour.results.to_text(&SystemInfo::current());
        if tour.from_command_line {
            print!("{text}");
            let complete = tour.results.complete();
            if !complete {
                eprintln!("litemark: some speed test steps did not report a time");
            }
            self.quit_command_line(if complete { 0 } else { 1 }, cx);
            return;
        }
        self.speed_report = Some(SpeedReport {
            results: tour.results,
            text: text.into(),
            copied: false,
        });
        self.prompt_selected_ix = 0;
        cx.notify();
    }

    /// Deletes each test note's run folder once no tab shows the note and no
    /// background read or test uses it (its tab was closed, or the note was
    /// saved elsewhere).
    pub(super) fn sweep_speed_note(&mut self) {
        if self.speed_note_dirs.is_empty() {
            return;
        }
        let running: Option<PathBuf> = self.speed_probe.as_ref().and_then(|p| {
            p.borrow()
                .tour
                .as_ref()
                .and_then(|tour| tour.note_path.parent().map(Path::to_path_buf))
        });
        let tabs = &self.tabs;
        let loading = self.note_loading.as_deref();
        let read_queue = &self.read_queue;
        let mut gone = Vec::new();
        self.speed_note_dirs.retain(|dir| {
            let in_dir = |path: &Path| path.starts_with(dir);
            let in_use = running.as_deref() == Some(dir.as_path())
                || tabs
                    .iter()
                    .any(|tab| tab.file_path.as_deref().is_some_and(in_dir))
                || loading.is_some_and(in_dir)
                || read_queue.iter().any(|(path, _)| in_dir(path));
            if !in_use {
                gone.push(dir.clone());
            }
            in_use
        });
        if !gone.is_empty() {
            remove_test_note_dirs(gone);
        }
    }

    pub(crate) fn copy_speed_results(&mut self, cx: &mut Context<Self>) {
        if let Some(report) = self.speed_report.as_mut() {
            cx.write_to_clipboard(ClipboardItem::new_string(report.text.to_string()));
            report.copied = true;
            cx.notify();
        }
    }

    pub(crate) fn close_speed_results(&mut self, cx: &mut Context<Self>) {
        self.speed_report = None;
        cx.notify();
    }

    /// The corner overlay: frame time, fps, memory and the current step.
    /// Its paint is the last in the window and stops each frame's clock.
    pub(super) fn render_speed_overlay(&self, theme: &Theme) -> Option<AnyElement> {
        let probe = self.speed_probe.clone()?;
        let now = Instant::now();
        let (latest, p95, fps, memory, step) = {
            let mut p = probe.borrow_mut();
            let step = p.active_step_label();
            (
                p.meter.latest(),
                p.meter.p95(),
                p.meter.frames_per_second(now),
                p.memory(now),
                step,
            )
        };
        let line = |text: String| {
            div()
                .text_size(px(11.0))
                .text_color(theme.text_primary)
                .child(text)
        };
        let fmt = |d: Option<Duration>| d.map_or("-".to_string(), bench::ms);
        let mut card = div()
            .id("speed-overlay")
            .absolute()
            .bottom(px(36.0))
            .right(px(16.0))
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .bg(theme.bg_modal)
            .border_1()
            .border_color(theme.border_surface)
            .shadow_lg()
            .font_family(Theme::FONT_MONO)
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(line(format!("frame {} · p95 {}", fmt(latest), fmt(p95))))
            .child(line(format!("{fps} fps")))
            .child(line(match memory {
                Some(m) => format!(
                    "memory {} MB · peak {} MB",
                    m.resident / 1_000_000,
                    m.peak / 1_000_000
                ),
                None => "memory -".to_string(),
            }));
        if let Some(step) = step {
            card = card.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_hi)
                    .child(format!("Speed test: {step}")),
            );
        }
        if cfg!(debug_assertions) {
            card = card.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child("Debug build: slower than release"),
            );
        }
        let clock = probe;
        card = card.child(
            canvas(
                |_, _, _| (),
                move |_, (), _, _| clock.borrow_mut().frame_painted(Instant::now()),
            )
            .absolute()
            .size_0(),
        );
        Some(card.into_any_element())
    }
}

/// Deletes test notes' run folders, off the UI thread.
fn remove_test_note_dirs(dirs: Vec<PathBuf>) {
    let _ = std::thread::Builder::new()
        .name("speed-test-cleanup".into())
        .spawn(move || {
            for dir in dirs {
                bench::remove_note_dir(&dir);
            }
        });
}

/// The results card.
pub(crate) fn render_speed_results_modal(
    report: &SpeedReport,
    focus_handle: FocusHandle,
    on_copy: impl Fn(&mut App) + 'static,
    on_close: impl Fn(&mut App) + 'static + Clone,
    theme: &Theme,
) -> impl IntoElement {
    let r = &report.results;
    let fmt = |d: Option<Duration>| d.map_or("not measured".to_string(), bench::ms);
    let row = |label: &'static str, value: String| {
        div()
            .flex()
            .justify_between()
            .gap(px(16.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(theme.border_subtle)
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(theme.text_muted)
                    .child(label),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.text_primary)
                    .child(value),
            )
    };
    let size = r.note.map_or(String::new(), |n| {
        format!("{:.0} MB note", n.bytes as f64 / 1_000_000.0)
    });
    let close_x = on_close.clone();
    div()
        .id("speed-results-backdrop")
        .key_context("PromptModal")
        .track_focus(&focus_handle)
        .absolute()
        .inset_0()
        .bg(rgba(0x00000099))
        .flex()
        .items_center()
        .justify_center()
        .p(px(16.0))
        .occlude()
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id("speed-results-card")
                .flex()
                .flex_col()
                .w(px(440.0))
                .max_w_full()
                .rounded(px(12.0))
                .bg(theme.bg_modal)
                .border_1()
                .border_color(theme.border_surface)
                .shadow_2xl()
                .overflow_hidden()
                .occlude()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(20.0))
                        .py(px(14.0))
                        .bg(theme.bg_modal_header)
                        .border_b_1()
                        .border_color(theme.border_subtle)
                        .child(
                            div()
                                .font_weight(FontWeight::BOLD)
                                .text_size(px(14.0))
                                .text_color(theme.text_primary)
                                .child(format!("Speed test · {size}")),
                        )
                        .child(
                            div()
                                .id("speed-results-close-x")
                                .p(px(4.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .hover(|h| h.bg(theme.bg_hover))
                                .on_click(move |_, _, cx| close_x(cx))
                                .child(render_icon("x", 16.0, theme.text_muted)),
                        ),
                )
                .child(
                    div()
                        .px(px(20.0))
                        .py(px(12.0))
                        .flex()
                        .flex_col()
                        .when(cfg!(debug_assertions), |s| {
                            s.child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.text_hi)
                                    .pb(px(6.0))
                                    .child("Debug build: these numbers are slower than a release build."),
                            )
                        })
                        .child(row("Open", fmt(r.open)))
                        .child(row(
                            "Scrolling, frame time at p95",
                            fmt(r.scroll_p95()),
                        ))
                        .child(row(
                            "Typing delay, median",
                            fmt(r.typing_p50()),
                        ))
                        .child(row(
                            "Peak memory",
                            r.peak_memory
                                .map_or("not measured".into(), |b| format!("{} MB", b / 1_000_000)),
                        ))
                        .child(row(
                            "Whole test",
                            r.total
                                .map_or("-".into(), |t| format!("{:.1} s", t.as_secs_f64())),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.0))
                        .px(px(20.0))
                        .py(px(14.0))
                        .border_t_1()
                        .border_color(theme.border_subtle)
                        .child(
                            div()
                                .id("speed-results-copy")
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .bg(theme.row_active)
                                .hover(|h| h.bg(theme.bg_hover))
                                .on_click(move |_, _, cx| on_copy(cx))
                                .child(render_icon(
                                    if report.copied { "check" } else { "copy" },
                                    14.0,
                                    theme.text_primary,
                                ))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(theme.text_primary)
                                        .child(if report.copied {
                                            "Copied"
                                        } else {
                                            "Copy results"
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .id("speed-results-close")
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .hover(|h| h.bg(theme.bg_hover))
                                .on_click(move |_, _, cx| on_close(cx))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(theme.text_primary)
                                        .child("Close"),
                                ),
                        ),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test as std_test;

    fn sample_tab() -> DocumentTab {
        DocumentTab::new(
            "test".into(),
            "test.md".into(),
            "Original".into(),
            None,
            None,
        )
    }

    #[std_test]
    fn speed_typing_does_not_mark_user_edits_saved_or_undo_them() {
        let mut tab = sample_tab();
        tab.edit(8..8, "x");
        let mut typing = SpeedTyping::start(&mut tab);
        tab.edit(9..9, "T");
        typing.typed += 1;
        assert!(typing.undo(&mut tab));
        assert_eq!(tab.content, "Originalx");
        assert!(tab.is_modified);
        assert!(tab.undo());
        assert_eq!(tab.content, "Original");
    }

    #[std_test]
    fn intervening_edit_or_caret_move_stops_speed_typing() {
        let mut tab = sample_tab();
        let mut typing = SpeedTyping::start(&mut tab);
        tab.edit(8..8, "T");
        typing.typed += 1;
        tab.place(0, false);
        assert!(!typing.uninterrupted(&tab));
        tab.edit(0..1, "X");
        tab.place(9, false);
        assert!(!typing.undo(&mut tab));
        assert_eq!(tab.content, "XriginalT");
        assert!(tab.is_modified);
    }

    fn sample_tour(step: Step, run: u64, note_path: PathBuf) -> Tour {
        let now = Instant::now();
        Tour {
            step,
            started: now,
            progress_at: now,
            results: SpeedResults::default(),
            note_path,
            note_len: 0,
            from_command_line: false,
            run,
            view_mode_before: ViewMode::Raw,
        }
    }

    fn temp_base(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("litemark-speed-unit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[std_test]
    fn active_step_label_and_time_limit_follow_pending_open() {
        let start = Instant::now();
        let mut probe = SpeedProbe {
            pending: Some(Pending {
                measure: Measure::Open,
                started: start,
                ready: false,
            }),
            tour: Some(sample_tour(Step::Scrolling { frame: 0 }, 1, PathBuf::new())),
            ..SpeedProbe::default()
        };
        // Even though `tour.step` already advanced to `Scrolling`, the pending
        // `Measure::Open` governs both the overlay label and the 30 s limit.
        assert_eq!(probe.active_step_label(), Some("Opening"));
        assert_eq!(probe.active_time_limit(), Some(OPEN_LIMIT));

        // Once the frame finishes painting, `progress_at` advances and control
        // hands over to `Scrolling` with its 10 s limit.
        let painted_at = start + Duration::from_secs(15);
        probe.pending.as_mut().unwrap().ready = true;
        probe.frame_painted(painted_at);
        assert!(probe.pending.is_none());
        assert_eq!(probe.tour.as_ref().unwrap().progress_at, painted_at);
        assert_eq!(probe.active_step_label(), Some("Scrolling"));
        assert_eq!(probe.active_time_limit(), Some(STEP_LIMIT));

        // An untimed pending step falls back to `tour.step`.
        probe.pending = Some(Pending {
            measure: Measure::Untimed,
            started: painted_at,
            ready: false,
        });
        assert_eq!(probe.active_step_label(), Some("Scrolling"));
        assert_eq!(probe.active_time_limit(), Some(STEP_LIMIT));
    }

    #[std_test]
    fn pending_open_enforces_open_limit_and_reports_opening_on_timeout() {
        let mut cx = gpui::TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("# Hi\n", cx));
        let now = Instant::now();
        view.update(cx, |app, _| {
            let probe = SpeedProbe {
                pending: Some(Pending {
                    measure: Measure::Open,
                    started: now,
                    ready: false,
                }),
                tour: Some(sample_tour(Step::Scrolling { frame: 0 }, 1, PathBuf::new())),
                ..SpeedProbe::default()
            };
            app.speed_probe = Some(Rc::new(RefCell::new(probe)));
            // 15 s exceeds STEP_LIMIT (10 s) but is within OPEN_LIMIT (30 s).
            app.backdate_speed_tour(Duration::from_secs(15));
        });
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                let probe = app.speed_probe.clone().unwrap();
                app.speed_tour_step(&probe, window, cx);
                assert!(app.speed_probe.is_some(), "Opening timed out at 15 s");
                assert!(app.error_message.is_none());
                // Past OPEN_LIMIT (30 s) fails and names "Opening", not "Scrolling".
                app.backdate_speed_tour(Duration::from_secs(20));
                app.speed_tour_step(&probe, window, cx);
            });
        });
        view.read_with(cx, |app, _| {
            assert!(app.speed_probe.is_none());
            let err = app.error_message.as_deref().unwrap_or_default();
            assert!(err.contains("\"Opening\""), "{err}");
            assert!(err.contains("30 s"), "{err}");
        });
    }

    #[std_test]
    fn sweep_speed_note_preserves_dirs_in_note_loading_and_read_queue() {
        let base = temp_base("sweep-queue");
        let dir_loading = bench::create_run_dir(&base).unwrap();
        let path_loading = bench::note_path_in(&dir_loading);
        bench::write_new_note(&path_loading, b"# Loading\n").unwrap();

        let dir_queued = bench::create_run_dir(&base).unwrap();
        let path_queued = bench::note_path_in(&dir_queued);
        bench::write_new_note(&path_queued, b"# Queued\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("", cx));
        view.update(cx, |app, _| {
            app.speed_note_dirs = vec![dir_loading.clone(), dir_queued.clone()];
            app.note_loading = Some(path_loading.clone());
            app.read_queue
                .push_back((path_queued.clone(), Box::new(|_, _, _| {})));
            app.sweep_speed_note();
            assert_eq!(app.speed_note_dirs.len(), 2);
            assert!(path_loading.exists());
            assert!(path_queued.exists());

            app.note_loading = None;
            app.read_queue.clear();
            app.sweep_speed_note();
            assert!(app.speed_note_dirs.is_empty());
        });
        let mut waited = 0;
        while (path_loading.exists() || path_queued.exists()) && waited < 200 {
            std::thread::sleep(Duration::from_millis(10));
            waited += 1;
        }
        assert!(!path_loading.exists());
        assert!(!path_queued.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[std_test]
    fn cancelled_async_open_drops_stale_load_without_error_or_zombie_tab() {
        let base = temp_base("cancel-async-open");
        let dir = bench::create_run_dir(&base).unwrap();
        let path = bench::note_path_in(&dir);
        bench::write_new_note(&path, b"# Big speed note\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("# Mine\n", cx));
        view.update(cx, |app, cx| {
            app.async_read_bytes = 0; // force start_big_read
            app.speed_runs = 1;
            app.speed_note_dirs.push(dir.clone());
            let probe = SpeedProbe {
                tour: Some(sample_tour(
                    Step::Opening {
                        requested: Instant::now(),
                    },
                    1,
                    path.clone(),
                )),
                ..SpeedProbe::default()
            };
            app.speed_probe = Some(Rc::new(RefCell::new(probe)));
            app.open_speed_note(1, path.clone(), cx);
            assert_eq!(app.note_loading.as_deref(), Some(path.as_path()));

            // Cancel mid-read: file stays on disk until the background read finishes.
            app.end_speed_test();
            assert!(path.exists(), "note deleted while start_big_read is active");
            assert_eq!(app.speed_note_dirs, vec![dir.clone()]);
        });

        cx.run_until_parked();

        view.read_with(cx, |app, _| {
            assert!(app.note_loading.is_none());
            assert!(
                app.error_message.is_none(),
                "spurious error: {:?}",
                app.error_message
            );
            assert!(
                app.tabs
                    .iter()
                    .all(|t| t.file_path.as_deref() != Some(path.as_path())),
                "zombie tab opened for cancelled run"
            );
            assert!(app.speed_note_dirs.is_empty());
        });

        // An active run whose read errors fails immediately instead of timing out.
        view.update(cx, |app, cx| {
            app.speed_runs = 2;
            let probe = SpeedProbe {
                tour: Some(sample_tour(
                    Step::Opening {
                        requested: Instant::now(),
                    },
                    2,
                    path.clone(),
                )),
                ..SpeedProbe::default()
            };
            app.speed_probe = Some(Rc::new(RefCell::new(probe)));
            app.finish_speed_note_open(
                2,
                "LiteMark speed test.md".into(),
                path.clone(),
                Err("disk read error".into()),
                cx,
            );
            assert!(app.speed_probe.is_none());
            assert!(app
                .error_message
                .as_deref()
                .is_some_and(|m| m.contains("disk read error")));
        });

        let mut waited = 0;
        while path.exists() && waited < 200 {
            std::thread::sleep(Duration::from_millis(10));
            waited += 1;
        }
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[std_test]
    fn end_speed_test_undoes_partial_typing_and_restores_find_state() {
        let mut cx = gpui::TestAppContext::single();
        let (view, cx) = cx.add_window_view(|_w, cx| LiteMarkApp::test_new("Original", cx));
        view.update(cx, |app, _| {
            // 1. Partial typing (3 chars typed): undone and marked unmodified.
            let tab = app.active_tab_mut().unwrap();
            let mut typing = SpeedTyping::start(tab);
            for ch in ["T", "h", "e"] {
                let end = tab.content.len();
                tab.edit(end..end, ch);
                typing.typed += 1;
            }
            assert_eq!(tab.content, "OriginalThe");
            assert!(tab.is_modified);
            let probe = SpeedProbe {
                tour: Some(sample_tour(Step::Typing(typing), 1, PathBuf::new())),
                ..SpeedProbe::default()
            };
            app.speed_probe = Some(Rc::new(RefCell::new(probe)));

            app.end_speed_test();
            let tab = app.active_tab().unwrap();
            assert_eq!(tab.content, "Original");
            assert!(!tab.is_modified);

            // 2. Zero-char typing (cancelled right after Step::ToEnd): safe no-op.
            let tab = app.active_tab_mut().unwrap();
            let typing0 = SpeedTyping::start(tab);
            let probe = SpeedProbe {
                tour: Some(sample_tour(Step::Typing(typing0), 2, PathBuf::new())),
                ..SpeedProbe::default()
            };
            app.speed_probe = Some(Rc::new(RefCell::new(probe)));
            app.end_speed_test();
            let tab = app.active_tab().unwrap();
            assert_eq!(tab.content, "Original");
            assert!(!tab.is_modified);

            // 3. SearchCleanup restores previous find_term and show_find_replace.
            app.find_term = SEARCH_WORD.to_string();
            app.show_find_replace = true;
            let probe = SpeedProbe {
                tour: Some(sample_tour(
                    Step::SearchCleanup {
                        term: "previous-query".into(),
                        shown: false,
                        case: true,
                    },
                    3,
                    PathBuf::new(),
                )),
                ..SpeedProbe::default()
            };
            app.speed_probe = Some(Rc::new(RefCell::new(probe)));

            app.match_case = false;
            app.end_speed_test();
            assert_eq!(app.find_term, "previous-query");
            assert!(!app.show_find_replace);
            assert!(app.match_case);
        });
    }
}
