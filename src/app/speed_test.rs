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
    Opening { requested: Instant },
    Scrolling { frame: usize },
    Switching { done: usize },
    Outline { targets: Vec<usize>, next: usize },
    Searching { term: String, shown: bool },
    SearchCleanup { term: String, shown: bool },
    ToEnd,
    Typing { typed: usize, original_len: usize },
    Finished,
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
            Step::ToEnd | Step::Typing { .. } => STEPS[6],
            Step::Finished => "Done",
        }
    }
}

/// A running tour.
#[derive(Debug)]
pub(crate) struct Tour {
    step: Step,
    started: Instant,
    results: SpeedResults,
    note_path: PathBuf,
    /// The note's size on disk, to tell when it has loaded.
    note_len: usize,
    /// Print the results and quit (`--speed-test`).
    from_command_line: bool,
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
    /// Settings → Run speed test, or `--speed-test`.
    pub(crate) fn start_speed_test(&mut self, from_command_line: bool, cx: &mut Context<Self>) {
        if self
            .speed_probe
            .as_ref()
            .is_some_and(|p| p.borrow().tour.is_some())
        {
            return; // one at a time
        }
        self.open_menu = None;
        self.speed_report = None;
        let probe = self
            .speed_probe
            .get_or_insert_with(|| Rc::new(RefCell::new(SpeedProbe::default())))
            .clone();
        let started = Instant::now();
        probe.borrow_mut().tour = Some(Tour {
            step: Step::Generating,
            started,
            results: SpeedResults::default(),
            note_path: bench::note_path_in(&self.speed_note_dir),
            note_len: 0,
            from_command_line,
        });
        // Build and write the note off the UI thread.
        let target = self.speed_note_bytes;
        let dir = self.speed_note_dir.clone();
        let task = cx.background_executor().spawn(async move {
            let began = Instant::now();
            let (note, shape) = generate_note(NOTE_SEED, target);
            let generated = began.elapsed();
            let path = bench::note_path_in(&dir);
            std::fs::create_dir_all(&dir)
                .and_then(|()| std::fs::write(&path, note.as_bytes()))
                .map(|()| (path, shape, generated))
        });
        cx.spawn(async move |this, cx| {
            let written = task.await;
            this.update(cx, |this, cx| {
                let Some(probe) = this.speed_probe.clone() else {
                    return;
                };
                match written {
                    Ok((path, shape, generated)) => {
                        {
                            let mut probe = probe.borrow_mut();
                            let Some(tour) = probe.tour.as_mut() else {
                                return;
                            };
                            tour.results.note = Some(shape);
                            tour.results.generate = Some(generated);
                            tour.note_len = shape.bytes;
                            tour.note_path = path.clone();
                            tour.step = Step::Opening {
                                requested: Instant::now(),
                            };
                        }
                        this.speed_note_open = true;
                        this.open_path(path, cx);
                    }
                    Err(err) => {
                        this.stop_speed_test();
                        this.show_error(format!("The speed test couldn't write its note: {err}"));
                    }
                }
                cx.notify();
            })
        })
        .detach();
        cx.notify();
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

    fn stop_speed_test(&mut self) {
        let keep = self.speed_probe.as_ref().is_some_and(|p| {
            let mut p = p.borrow_mut();
            p.tour = None;
            p.pending = None;
            p.overlay_by_hand
        });
        if !keep {
            self.speed_probe = None;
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
            let from_command_line = probe
                .borrow()
                .tour
                .as_ref()
                .is_some_and(|tour| tour.from_command_line);
            self.stop_speed_test();
            let message =
                "The speed test stopped because its note was closed or another tab was opened.";
            if from_command_line {
                eprintln!("litemark: {message}");
                cx.quit();
                return;
            }
            self.show_error(message);
            cx.notify();
            return;
        }
        let now = Instant::now();
        let mut next = step.clone();
        let mut pending: Option<(Measure, Instant)> = None;
        match step {
            Step::Generating => {}
            Step::Opening { requested } => {
                // `open_path` may have read the note off the UI thread; the
                // clock started when it was asked to open.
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
                    };
                    if let Step::Searching { term, .. } = &next {
                        self.find_term = term.clone();
                    }
                }
            }
            Step::Searching { term, shown } => {
                self.find_term = SEARCH_WORD.to_string();
                self.show_find_replace = true;
                self.find_hits_key = None;
                self.find_index = None;
                self.refresh_find();
                self.find_next();
                let hits = self.find_hits.len();
                if let Some(tour) = probe.borrow_mut().tour.as_mut() {
                    tour.results.search_hits = hits;
                }
                pending = Some((Measure::Search, now));
                next = Step::SearchCleanup { term, shown };
            }
            Step::SearchCleanup { term, shown } => {
                self.find_term = term;
                self.show_find_replace = shown;
                self.find_hits_key = None;
                self.refresh_find();
                self.field_focus = TextInput::Editor;
                self.field_owns_keys = false;
                self.applied_focus = None;
                next = Step::ToEnd;
            }
            Step::ToEnd => {
                let original_len = self.active_tab().map_or(0, |tab| tab.content.len());
                if let Some(tab) = self.active_tab_mut() {
                    tab.place(original_len, false);
                }
                self.scroll_caret_to_top();
                pending = Some((Measure::Untimed, now));
                next = Step::Typing {
                    typed: 0,
                    original_len,
                };
            }
            Step::Typing {
                typed,
                original_len,
            } => {
                if typed < TYPED_CHARS {
                    let at = typed % TYPED_TEXT.len();
                    self.replace_text_in_range(None, &TYPED_TEXT[at..at + 1], window, cx);
                    pending = Some((Measure::Typing, now));
                    next = Step::Typing {
                        typed: typed + 1,
                        original_len,
                    };
                } else {
                    self.undo_speed_typing(original_len);
                    next = Step::Finished;
                }
            }
            Step::Finished => {
                self.finish_speed_test(probe, cx);
                return;
            }
        }
        {
            let mut state = probe.borrow_mut();
            if let Some(tour) = state.tour.as_mut() {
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

    /// Takes the typed characters back out, so the note is as generated.
    fn undo_speed_typing(&mut self, original_len: usize) {
        if let Some(tab) = self.active_tab_mut() {
            let mut guard = 0;
            while tab.content.len() > original_len && guard < TYPED_CHARS * 2 {
                if !tab.undo() {
                    break;
                }
                guard += 1;
            }
            if tab.content.len() == original_len {
                tab.is_modified = false;
            }
        }
    }

    fn finish_speed_test(&mut self, probe: &Rc<RefCell<SpeedProbe>>, cx: &mut Context<Self>) {
        let tour = probe.borrow_mut().tour.take();
        probe.borrow_mut().pending = None;
        let Some(mut tour) = tour else {
            return;
        };
        tour.results.peak_memory = bench::memory().map(|m| m.peak);
        tour.results.total = Some(tour.started.elapsed());
        let text = tour.results.to_text(&SystemInfo::current());
        if !probe.borrow().overlay_by_hand {
            self.speed_probe = None;
        }
        if tour.from_command_line {
            print!("{text}");
            if !tour.results.complete() {
                eprintln!("litemark: some speed test steps did not report a time");
            }
            remove_test_note_dir(self.speed_note_dir.clone());
            cx.quit();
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

    /// The test note's tab was closed (or saved elsewhere): delete the note.
    pub(super) fn sweep_speed_note(&mut self) {
        if !self.speed_note_open {
            return;
        }
        let open = self
            .tabs
            .iter()
            .any(|tab| tab.file_path.as_deref().is_some_and(bench::is_test_note));
        let running = self
            .speed_probe
            .as_ref()
            .is_some_and(|p| p.borrow().tour.is_some());
        if !open && !running {
            self.speed_note_open = false;
            remove_test_note_dir(self.speed_note_dir.clone());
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
            let step = p.tour.as_ref().map(|t| t.step.label());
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

/// Deletes the test note, off the UI thread.
fn remove_test_note_dir(dir: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("speed-test-cleanup".into())
        .spawn(move || bench::remove_note_dir(&dir));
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
