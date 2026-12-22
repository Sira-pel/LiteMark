//! The built-in speed test: a generated note, frame timing and the results
//! text. Settings → Speed test (or `litemark --speed-test`) runs a scripted
//! tour over a 15 MB note; the app side lives in `app/speed_test.rs`.
//!
//! Nothing here runs unless the overlay or the test is on: normal editing
//! never touches the meter, the clock or the memory probe.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Size of the note the full test opens.
pub const NOTE_BYTES: usize = 15_000_000;
/// Same seed every run, so every run opens the same bytes.
pub const NOTE_SEED: u64 = 0x11fe_3a2c_0de5_eed5;
/// The word the search step looks for. It is in the generator's word list.
pub const SEARCH_WORD: &str = "lantern";
/// Characters typed at the end of the note.
pub const TYPED_CHARS: usize = 200;
/// Frames the scroll step takes from the top of the note to the bottom.
pub const SCROLL_FRAMES: usize = 240;
/// Headings the outline step jumps to.
pub const OUTLINE_JUMPS: usize = 10;

/// Each run's folder is this, then the process id, the time and a counter.
const DIR_PREFIX: &str = "litemark-speed-test-";
const FILE_NAME: &str = "LiteMark speed test.md";

/// Where the test folders go. The note never goes in the notes folder.
pub fn note_base() -> PathBuf {
    std::env::temp_dir()
}

/// Makes a new, private folder for one run under `base`: a name no other
/// run uses, made with `create_dir` so it fails rather than reuse a folder
/// (or a link) someone else put there, and readable only by this user.
pub fn create_run_dir(base: &Path) -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt as _;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    let mut last_err = None;
    for _ in 0..8 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("{DIR_PREFIX}{}-{nanos}-{n}", std::process::id()));
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => last_err = Some(err),
            Err(err) => return Err(err),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("no free folder name")))
}

pub fn note_path_in(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

/// Writes the note as a new file: never through a link, never over a file
/// that is already there.
pub fn write_new_note(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    if let Err(err) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(err);
    }
    Ok(())
}

/// True for the generated note, so it stays out of the reopened tabs and the
/// recent notes. Compares two names; no allocation.
pub fn is_test_note(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == FILE_NAME)
        && path
            .parent()
            .and_then(Path::file_name)
            .and_then(|dir| dir.to_str())
            .is_some_and(|dir| dir.starts_with(DIR_PREFIX))
}

/// A user may have saved a copy alongside the generated note. Only delete
/// our note and remove the directory if it is empty.
pub fn remove_note_dir(dir: &Path) {
    let _ = std::fs::remove_file(note_path_in(dir));
    let _ = std::fs::remove_dir(dir);
}

/// A run folder made longer ago than this belongs to a run that never
/// finished (the app was killed or crashed mid-test): a run takes a few
/// minutes at most, so a run still going is never this old.
const STALE_RUN: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Which process made run folder `name`, and when, read from its name
/// (`{DIR_PREFIX}{pid}-{nanos}-{n}`). `None` for any other name.
fn run_dir_origin(name: &str) -> Option<(u32, std::time::SystemTime)> {
    let mut parts = name.strip_prefix(DIR_PREFIX)?.split('-');
    let pid: u32 = parts.next()?.parse().ok()?;
    let nanos: u64 = parts.next()?.parse().ok()?;
    let _n: u64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let created = std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_nanos(nanos))?;
    Some((pid, created))
}

/// Whether process `pid` may still be running. A run folder whose process
/// is still running may hold a note that is open in a tab (this window's or
/// another LiteMark's), however old it is. When it can't tell, it says yes,
/// so the folder is kept.
pub fn process_alive(pid: u32) -> bool {
    pid == std::process::id() || os_process_alive(pid)
}

#[cfg(unix)]
fn os_process_alive(pid: u32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    // 0 and negative pids name process groups: no run folder has one.
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 sends nothing; it only checks that the process exists.
    if unsafe { kill(pid, 0) } == 0 {
        return true;
    }
    // EPERM (1 on Linux and macOS): it exists, run by another user.
    std::io::Error::last_os_error().raw_os_error() == Some(1)
}

#[cfg(windows)]
fn os_process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: the handle is checked before use and closed after.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(process, &mut code) != 0;
        CloseHandle(process);
        !ok || code == STILL_ACTIVE
    }
}

#[cfg(not(any(unix, windows)))]
fn os_process_alive(_pid: u32) -> bool {
    true
}

/// Removes the run folders under `base` that runs which never finished left
/// behind: only folders named as [`create_run_dir`] names them, made more
/// than [`STALE_RUN`] before `now` by a process that is no longer running,
/// never through a link, and, as [`remove_note_dir`] does, only the
/// generated note and then the folder if nothing else is in it. Returns how
/// many folders went.
pub fn remove_stale_run_dirs(base: &Path, now: std::time::SystemTime) -> usize {
    remove_stale_run_dirs_with(base, now, process_alive)
}

/// [`remove_stale_run_dirs`] with `alive` telling which processes still run.
fn remove_stale_run_dirs_with(
    base: &Path,
    now: std::time::SystemTime,
    alive: impl Fn(u32) -> bool,
) -> usize {
    let Ok(entries) = std::fs::read_dir(base) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Some((pid, created)) = entry.file_name().to_str().and_then(run_dir_origin) else {
            continue;
        };
        // A folder from the future (a clock change) is left alone too.
        if now
            .duration_since(created)
            .map_or(true, |age| age < STALE_RUN)
        {
            continue;
        }
        // Its process still runs: its note may be open in a tab, however
        // long ago the test ran.
        if alive(pid) {
            continue;
        }
        // `file_type` does not follow links.
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let dir = entry.path();
        remove_note_dir(&dir);
        if std::fs::symlink_metadata(&dir).is_err() {
            removed += 1;
        }
    }
    removed
}

/// [`remove_stale_run_dirs`] off the UI thread, at launch.
pub fn remove_stale_run_dirs_in_background(base: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("speed-test-sweep".into())
        .spawn(move || {
            remove_stale_run_dirs(&base, std::time::SystemTime::now());
        });
}

// ---------------------------------------------------------------------------
// Note generator

/// xorshift64*: small, fast and the same on every platform.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below(hi - lo + 1)
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

const WORDS: &[&str] = &[
    "the", "note", "editor", "river", "quick", "paper", "window", "garden", "morning", "signal",
    "market", "lantern", "harbor", "silver", "planet", "bridge", "orange", "thunder", "valley",
    "pencil", "engine", "copper", "meadow", "rocket", "violet", "anchor", "cobalt", "summit",
    "forest", "ember", "glacier", "tundra", "beacon", "canyon", "delta", "falcon", "granite",
    "horizon", "island", "jasmine", "kernel", "ledger", "marble", "nectar", "oasis", "pixel",
    "quartz", "ripple", "saffron", "timber", "umbra", "vertex", "willow", "yonder", "zephyr",
    "and", "with", "from", "into", "over", "under", "about", "while", "a", "of", "to", "in", "is",
    "was",
];

const LANGS: &[&str] = &["rust", "python", "js", "go", "bash"];

fn words(rng: &mut Rng, out: &mut String, count: usize) {
    for i in 0..count {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(rng.pick(WORDS));
    }
}

fn sentence(rng: &mut Rng, out: &mut String, block: usize) {
    let start = out.len();
    let n = rng.range(6, 14);
    words(rng, out, n);
    if let Some(first) = out[start..].chars().next() {
        let upper: String = first.to_uppercase().collect();
        out.replace_range(start..start + first.len_utf8(), &upper);
    }
    match rng.below(9) {
        0 => {
            out.push_str(" **");
            words(rng, out, 2);
            out.push_str("**");
        }
        1 => {
            out.push_str(" *");
            words(rng, out, 2);
            out.push('*');
        }
        2 => {
            out.push_str(" `");
            out.push_str(rng.pick(WORDS));
            out.push_str("()`");
        }
        3 => {
            let _ = write!(
                out,
                " [see {}](https://example.com/{block})",
                rng.pick(WORDS)
            );
        }
        4 => {
            out.push_str(" ==");
            out.push_str(rng.pick(WORDS));
            out.push_str("==");
        }
        _ => {}
    }
    out.push('.');
}

fn paragraph(rng: &mut Rng, out: &mut String, block: usize) {
    for i in 0..rng.range(2, 4) {
        if i > 0 {
            out.push(' ');
        }
        sentence(rng, out, block);
    }
    out.push('\n');
}

fn list(rng: &mut Rng, out: &mut String, ordered: bool) {
    let tasks = !ordered && rng.below(3) == 0;
    for i in 0..rng.range(3, 6) {
        if ordered {
            let _ = write!(out, "{}. ", i + 1);
        } else if tasks {
            out.push_str(if rng.below(2) == 0 {
                "- [ ] "
            } else {
                "- [x] "
            });
        } else {
            out.push_str("- ");
        }
        let n = rng.range(3, 9);
        words(rng, out, n);
        out.push('\n');
    }
}

fn table(rng: &mut Rng, out: &mut String) {
    let cols = rng.range(3, 4);
    let rows = rng.range(3, 8);
    for c in 0..cols {
        out.push_str("| ");
        out.push_str(rng.pick(WORDS));
        if c + 1 == cols {
            out.push_str(" |\n");
        } else {
            out.push(' ');
        }
    }
    out.push_str(&"| --- ".repeat(cols));
    out.push_str("|\n");
    for _ in 0..rows {
        for c in 0..cols {
            out.push_str("| ");
            if c == cols - 1 {
                let _ = write!(out, "{}", rng.range(1, 9999));
            } else {
                let n = rng.range(1, 3);
                words(rng, out, n);
            }
            out.push(' ');
        }
        out.push_str("|\n");
    }
}

fn code(rng: &mut Rng, out: &mut String, block: usize) {
    out.push_str("```");
    out.push_str(rng.pick(LANGS));
    out.push('\n');
    for line in 0..rng.range(4, 10) {
        let indent = if line == 0 { 0 } else { 4 };
        let _ = writeln!(
            out,
            "{:indent$}let {}_{block} = {}({line}); // {}",
            "",
            rng.pick(WORDS),
            rng.pick(WORDS),
            rng.pick(WORDS),
        );
    }
    out.push_str("```\n");
}

fn quote(rng: &mut Rng, out: &mut String, block: usize) {
    out.push_str("> ");
    sentence(rng, out, block);
    out.push('\n');
}

/// What the generator made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteShape {
    pub bytes: usize,
    pub blocks: usize,
    pub headings: usize,
}

/// A deterministic Markdown note of at least `target_bytes`: headings,
/// paragraphs with inline styles and links, lists, task lists, tables, code
/// blocks and quotes. The same seed and size always give the same bytes.
pub fn generate_note(seed: u64, target_bytes: usize) -> (String, NoteShape) {
    let mut rng = Rng::new(seed);
    let mut out = String::with_capacity(target_bytes + 4096);
    let mut shape = NoteShape {
        bytes: 0,
        blocks: 0,
        headings: 0,
    };
    out.push_str("# LiteMark speed test\n\n");
    out.push_str(
        "This note was generated by LiteMark's speed test. It is deleted when its tab \
         closes, unless you save it somewhere else.\n\n",
    );
    let mut section = 0usize;
    while out.len() < target_bytes {
        let block = shape.blocks;
        if block.is_multiple_of(40) {
            section += 1;
            let _ = write!(out, "## Section {section}: ");
            words(&mut rng, &mut out, 3);
            out.push('\n');
            shape.headings += 1;
        } else {
            match rng.below(100) {
                0..=54 => paragraph(&mut rng, &mut out, block),
                55..=64 => list(&mut rng, &mut out, false),
                65..=69 => list(&mut rng, &mut out, true),
                70..=75 => table(&mut rng, &mut out),
                76..=85 => code(&mut rng, &mut out, block),
                86..=91 => quote(&mut rng, &mut out, block),
                _ => {
                    out.push_str("### ");
                    words(&mut rng, &mut out, 4);
                    out.push('\n');
                    shape.headings += 1;
                }
            }
        }
        out.push('\n');
        shape.blocks += 1;
    }
    shape.bytes = out.len();
    (out, shape)
}

// ---------------------------------------------------------------------------
// Frame meter

/// Frames kept for the overlay's 95th percentile.
const METER_FRAMES: usize = 120;

/// Recent frames: how long each took to build and paint, and when it began.
#[derive(Debug, Default)]
pub struct FrameMeter {
    /// `(began, work)` for the last [`METER_FRAMES`] frames, oldest first.
    frames: std::collections::VecDeque<(Instant, Duration)>,
    /// Starts of the frames of about the last second, oldest first, for the
    /// frame rate: kept apart from `frames`, whose cap would hold the rate
    /// at 120 on a faster screen.
    recent: std::collections::VecDeque<Instant>,
    /// Start of the frame being built, if it hasn't painted yet.
    open: Option<Instant>,
}

impl FrameMeter {
    pub fn begin(&mut self, now: Instant) {
        self.open = Some(now);
    }

    /// The frame finished painting. Returns its work time.
    pub fn end(&mut self, now: Instant) -> Option<Duration> {
        let began = self.open.take()?;
        let work = now.saturating_duration_since(began);
        if self.frames.len() == METER_FRAMES {
            self.frames.pop_front();
        }
        self.frames.push_back((began, work));
        while self
            .recent
            .front()
            .is_some_and(|&at| began.saturating_duration_since(at) > Duration::from_secs(1))
        {
            self.recent.pop_front();
        }
        self.recent.push_back(began);
        Some(work)
    }

    pub fn latest(&self) -> Option<Duration> {
        self.frames.back().map(|&(_, work)| work)
    }

    pub fn p95(&self) -> Option<Duration> {
        let mut works: Vec<Duration> = self.frames.iter().map(|&(_, w)| w).collect();
        percentile(&mut works, 95)
    }

    /// Frames drawn in the second before `now`. It counts real redraws, so
    /// an idle window reads low.
    pub fn frames_per_second(&self, now: Instant) -> usize {
        self.recent
            .iter()
            .rev()
            .take_while(|&&began| now.saturating_duration_since(began) <= Duration::from_secs(1))
            .count()
    }
}

/// Nearest-rank percentile (`pct` of 100). Sorts `values`.
pub fn percentile(values: &mut [Duration], pct: usize) -> Option<Duration> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let rank = (values.len() * pct.min(100)).div_ceil(100).max(1);
    Some(values[rank - 1])
}

// ---------------------------------------------------------------------------
// Memory

/// Resident memory of this process, now and at its peak, in bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Memory {
    pub resident: u64,
    pub peak: u64,
}

/// Reads the process's memory from the operating system. `None` where the
/// platform gives no answer.
pub fn memory() -> Option<Memory> {
    os_memory()
}

#[cfg(target_os = "linux")]
fn os_memory() -> Option<Memory> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let field = |name: &str| -> Option<u64> {
        let line = status.lines().find(|l| l.starts_with(name))?;
        let kb: u64 = line[name.len()..]
            .trim()
            .trim_end_matches("kB")
            .trim()
            .parse()
            .ok()?;
        Some(kb * 1024)
    };
    let resident = field("VmRSS:")?;
    Some(Memory {
        resident,
        peak: field("VmHWM:").unwrap_or(resident),
    })
}

#[cfg(windows)]
fn os_memory() -> Option<Memory> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: the counters struct is plain data, sized by `cb`, and the
    // pseudo handle from GetCurrentProcess needs no closing.
    unsafe {
        let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) == 0 {
            return None;
        }
        Some(Memory {
            resident: counters.WorkingSetSize as u64,
            peak: counters.PeakWorkingSetSize as u64,
        })
    }
}

#[cfg(target_os = "macos")]
fn os_memory() -> Option<Memory> {
    // mach_task_basic_info from <mach/task_info.h>.
    #[repr(C)]
    #[derive(Default)]
    struct MachTaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: [i32; 2],
        system_time: [i32; 2],
        policy: i32,
        suspend_count: i32,
    }
    const MACH_TASK_BASIC_INFO: u32 = 20;
    extern "C" {
        static mach_task_self_: u32;
        fn task_info(task: u32, flavor: u32, info: *mut i32, count: *mut u32) -> i32;
    }
    let mut info = MachTaskBasicInfo::default();
    let mut count = (std::mem::size_of::<MachTaskBasicInfo>() / 4) as u32;
    // SAFETY: `count` bounds what task_info writes into `info`.
    let status = unsafe {
        task_info(
            mach_task_self_,
            MACH_TASK_BASIC_INFO,
            (&mut info as *mut MachTaskBasicInfo).cast(),
            &mut count,
        )
    };
    (status == 0).then_some(Memory {
        resident: info.resident_size,
        peak: info.resident_size_max,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn os_memory() -> Option<Memory> {
    None
}

// ---------------------------------------------------------------------------
// Results

/// The machine the test ran on, for the copied results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemInfo {
    pub version: String,
    pub os: String,
    pub cpu: String,
    pub threads: usize,
    pub release_build: bool,
}

impl SystemInfo {
    pub fn current() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION").to_string(),
            os: format!("{} {}", os_name(), std::env::consts::ARCH),
            cpu: cpu_name().unwrap_or_else(|| "unknown CPU".to_string()),
            threads: std::thread::available_parallelism().map_or(1, |n| n.get()),
            release_build: !cfg!(debug_assertions),
        }
    }
}

fn os_name() -> &'static str {
    match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "macOS",
        "windows" => "Windows",
        other => other,
    }
}

fn cpu_name() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let info = std::fs::read_to_string("/proc/cpuinfo").ok()?;
        let line = info.lines().find(|l| l.starts_with("model name"))?;
        Some(line.split_once(':')?.1.trim().to_string())
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("sysctl")
            .args(["-n", "machdep.cpu.brand_string"])
            .output()
            .ok()?;
        let name = String::from_utf8(out.stdout).ok()?.trim().to_string();
        (!name.is_empty()).then_some(name)
    }
    #[cfg(windows)]
    {
        std::env::var("PROCESSOR_IDENTIFIER").ok()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

/// What one run measured. Every time is wall clock on the UI thread's
/// frames: an edit or a jump counts until the frame showing it is painted.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpeedResults {
    pub note: Option<NoteShape>,
    pub generate: Option<Duration>,
    /// From asking to open the note until its first full frame is painted.
    pub open: Option<Duration>,
    /// Work time of each frame while scrolling top to bottom.
    pub scroll_frames: Vec<Duration>,
    /// Raw ⇄ WYSIWYG, each switch until painted.
    pub view_switches: Vec<Duration>,
    /// Each outline jump until painted.
    pub outline_jumps: Vec<Duration>,
    pub search: Option<Duration>,
    pub search_hits: usize,
    /// Each typed character until painted.
    pub typing: Vec<Duration>,
    pub peak_memory: Option<u64>,
    pub total: Option<Duration>,
}

/// The step names, in order; also what the overlay shows.
pub const STEPS: [&str; 7] = [
    "Generating note",
    "Opening",
    "Scrolling",
    "Switching view",
    "Outline jumps",
    "Searching",
    "Typing",
];

impl SpeedResults {
    /// True when every step reported a time.
    pub fn complete(&self) -> bool {
        self.note.is_some()
            && self.generate.is_some()
            && self.open.is_some()
            && !self.scroll_frames.is_empty()
            && !self.view_switches.is_empty()
            && !self.outline_jumps.is_empty()
            && self.search.is_some()
            && self.typing.len() == TYPED_CHARS
    }

    pub fn scroll_p95(&self) -> Option<Duration> {
        percentile(&mut self.scroll_frames.clone(), 95)
    }

    pub fn typing_p50(&self) -> Option<Duration> {
        percentile(&mut self.typing.clone(), 50)
    }

    pub fn typing_p95(&self) -> Option<Duration> {
        percentile(&mut self.typing.clone(), 95)
    }

    /// Plain text for the README or a post.
    pub fn to_text(&self, system: &SystemInfo) -> String {
        let mut out = String::new();
        let build = if system.release_build {
            "release build"
        } else {
            "debug build: not representative, use a release build"
        };
        let _ = writeln!(out, "LiteMark {} speed test ({build})", system.version);
        let _ = writeln!(
            out,
            "{}, {}, {} threads",
            system.os, system.cpu, system.threads
        );
        if let Some(note) = self.note {
            let _ = write!(
                out,
                "Note: {:.1} MB, {} blocks, {} headings",
                note.bytes as f64 / 1_000_000.0,
                group(note.blocks),
                group(note.headings),
            );
            if let Some(generate) = self.generate {
                let _ = write!(out, " (generated in {})", ms(generate));
            }
            out.push('\n');
        }
        let line = |out: &mut String, label: &str, value: Option<String>| {
            let _ = writeln!(
                out,
                "{label}: {}",
                value.unwrap_or_else(|| "not measured".into())
            );
        };
        line(
            &mut out,
            "Open (read, parse, first frame)",
            self.open.map(ms),
        );
        line(
            &mut out,
            "Scroll top to bottom",
            self.scroll_p95().map(|p95| {
                format!(
                    "{} per frame at p95, worst {}, {} frames",
                    ms(p95),
                    ms(self.scroll_frames.iter().copied().max().unwrap_or_default()),
                    self.scroll_frames.len()
                )
            }),
        );
        line(
            &mut out,
            "Raw/WYSIWYG switch",
            (!self.view_switches.is_empty()).then(|| {
                self.view_switches
                    .iter()
                    .map(|d| ms(*d))
                    .collect::<Vec<_>>()
                    .join(", ")
            }),
        );
        line(
            &mut out,
            &format!("Outline jump ({} headings)", self.outline_jumps.len()),
            (!self.outline_jumps.is_empty()).then(|| {
                let avg =
                    self.outline_jumps.iter().sum::<Duration>() / self.outline_jumps.len() as u32;
                let worst = self.outline_jumps.iter().copied().max().unwrap_or_default();
                format!("{} average, worst {}", ms(avg), ms(worst))
            }),
        );
        line(
            &mut out,
            &format!(
                "Search \"{SEARCH_WORD}\" ({} hits)",
                group(self.search_hits)
            ),
            self.search.map(ms),
        );
        line(
            &mut out,
            &format!(
                "Typing ({} characters, key to painted frame)",
                self.typing.len()
            ),
            self.typing_p50()
                .zip(self.typing_p95())
                .map(|(p50, p95)| format!("{} median, {} at p95", ms(p50), ms(p95))),
        );
        line(
            &mut out,
            "Peak memory",
            self.peak_memory
                .map(|bytes| format!("{} MB", bytes / 1_000_000)),
        );
        if let Some(total) = self.total {
            let _ = writeln!(out, "Whole test: {:.1} s", total.as_secs_f64());
        }
        out
    }
}

/// Milliseconds with one decimal under 100 ms, whole above.
pub fn ms(d: Duration) -> String {
    let value = d.as_secs_f64() * 1000.0;
    if value < 100.0 {
        format!("{value:.1} ms")
    } else {
        format!("{value:.0} ms")
    }
}

/// 82345 → "82,345".
fn group(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // `use gpui::*` elsewhere in the crate shadows `test`; pin the std one.
    use core::prelude::v1::test as std_test;

    #[std_test]
    fn same_seed_and_size_give_the_same_note() {
        let (a, shape_a) = generate_note(NOTE_SEED, 200_000);
        let (b, shape_b) = generate_note(NOTE_SEED, 200_000);
        assert_eq!(a, b);
        assert_eq!(shape_a, shape_b);
        let (c, _) = generate_note(NOTE_SEED ^ 1, 200_000);
        assert_ne!(a, c, "another seed gives another note");
    }

    #[std_test]
    fn note_reaches_its_size_and_has_every_kind_of_block() {
        let (note, shape) = generate_note(NOTE_SEED, 300_000);
        assert!(
            note.len() >= 300_000 && note.len() < 302_000,
            "{}",
            note.len()
        );
        assert_eq!(shape.bytes, note.len());
        for needle in [
            "\n## Section",
            "\n### ",
            "\n- [",
            "\n1. ",
            "\n| --- ",
            "\n```rust",
            "\n> ",
        ] {
            assert!(note.contains(needle), "missing {needle:?}");
        }
        for inline in ["**", "](https://example.com/", "`", "=="] {
            assert!(note.contains(inline), "missing {inline:?}");
        }
        assert!(note.contains(SEARCH_WORD));
        // Every fence is closed.
        assert_eq!(note.matches("```").count() % 2, 0);
    }

    #[std_test]
    fn full_size_note_is_about_80k_blocks() {
        let (note, shape) = generate_note(NOTE_SEED, NOTE_BYTES);
        assert!(note.len() >= NOTE_BYTES);
        assert!(
            (60_000..=110_000).contains(&shape.blocks),
            "{} blocks",
            shape.blocks
        );
    }

    #[std_test]
    fn test_note_path_is_recognised_and_others_are_not() {
        let base = std::env::temp_dir().join(format!("litemark-st-paths-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let dir = create_run_dir(&base).unwrap();
        assert!(is_test_note(&note_path_in(&dir)));
        assert!(!is_test_note(Path::new(
            "/home/me/Notes/LiteMark speed test.md"
        )));
        assert!(!is_test_note(&dir.join("other.md")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[std_test]
    fn each_run_gets_its_own_private_folder_and_a_new_note() {
        let base = std::env::temp_dir().join(format!("litemark-st-runs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let a = create_run_dir(&base).unwrap();
        let b = create_run_dir(&base).unwrap();
        assert_ne!(a, b, "two runs never share a folder");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&a).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{mode:o}");
        }
        let note = note_path_in(&a);
        write_new_note(&note, b"# one\n").unwrap();
        // A note that is already there (or a link put in its place) is
        // never written through.
        assert!(write_new_note(&note, b"# two\n").is_err());
        assert_eq!(std::fs::read(&note).unwrap(), b"# one\n");
        #[cfg(unix)]
        {
            let target = base.join("target.md");
            std::fs::write(&target, b"keep").unwrap();
            let link = note_path_in(&b);
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(write_new_note(&link, b"overwritten").is_err());
            assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        }
        remove_note_dir(&a);
        assert!(!a.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[std_test]
    fn cleanup_preserves_other_files() {
        let dir = create_run_dir(&std::env::temp_dir()).unwrap();
        let note = note_path_in(&dir);
        write_new_note(&note, b"generated").unwrap();
        let copy = dir.join("My saved copy.md");
        std::fs::write(&copy, "keep me").unwrap();
        remove_note_dir(&dir);
        assert!(!note.exists());
        assert_eq!(
            std::fs::read_to_string(&copy).ok().as_deref(),
            Some("keep me")
        );
        std::fs::remove_file(copy).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[std_test]
    fn percentile_is_nearest_rank() {
        let mut v: Vec<Duration> = (1..=100).map(Duration::from_millis).collect();
        assert_eq!(percentile(&mut v, 95), Some(Duration::from_millis(95)));
        assert_eq!(percentile(&mut v, 50), Some(Duration::from_millis(50)));
        let mut one = vec![Duration::from_millis(7)];
        assert_eq!(percentile(&mut one, 95), Some(Duration::from_millis(7)));
        assert_eq!(percentile(&mut [], 95), None);
    }

    #[std_test]
    fn meter_keeps_recent_frames() {
        let mut meter = FrameMeter::default();
        let t0 = Instant::now();
        assert_eq!(meter.end(t0), None, "no frame was open");
        for i in 0..200u64 {
            let began = t0 + Duration::from_millis(i * 10);
            meter.begin(began);
            meter.end(began + Duration::from_millis(i % 10));
        }
        assert_eq!(meter.latest(), Some(Duration::from_millis(9)));
        assert_eq!(meter.p95(), Some(Duration::from_millis(9)));
        // Frames began every 10 ms: about 100 in the last second.
        let fps = meter.frames_per_second(t0 + Duration::from_millis(1990));
        assert!((99..=101).contains(&fps), "{fps}");
    }

    #[std_test]
    fn meter_reads_rates_over_120_fps() {
        let mut meter = FrameMeter::default();
        let t0 = Instant::now();
        // A 240 Hz screen: a frame every 4,166 µs for two seconds.
        for i in 0..480u64 {
            let began = t0 + Duration::from_micros(i * 4_166);
            meter.begin(began);
            meter.end(began + Duration::from_millis(1));
        }
        let fps = meter.frames_per_second(t0 + Duration::from_micros(479 * 4_166));
        assert!((239..=241).contains(&fps), "{fps}");
        assert!(meter.recent.len() <= 242, "{}", meter.recent.len());
    }

    #[std_test]
    fn results_text_snapshot() {
        let results = SpeedResults {
            note: Some(NoteShape {
                bytes: 15_000_123,
                blocks: 82_345,
                headings: 6_789,
            }),
            generate: Some(Duration::from_millis(412)),
            open: Some(Duration::from_millis(812)),
            scroll_frames: (1..=20).map(Duration::from_millis).collect(),
            view_switches: vec![Duration::from_micros(95_400), Duration::from_millis(88)],
            outline_jumps: vec![Duration::from_millis(4), Duration::from_millis(8)],
            search: Some(Duration::from_micros(38_250)),
            search_hits: 12_345,
            typing: vec![Duration::from_micros(2_100); TYPED_CHARS],
            peak_memory: Some(312_400_000),
            total: Some(Duration::from_millis(14_250)),
        };
        assert!(results.complete());
        let system = SystemInfo {
            version: "0.20.0".into(),
            os: "Linux x86_64".into(),
            cpu: "Test CPU @ 3.0GHz".into(),
            threads: 8,
            release_build: true,
        };
        let expected = "\
LiteMark 0.20.0 speed test (release build)
Linux x86_64, Test CPU @ 3.0GHz, 8 threads
Note: 15.0 MB, 82,345 blocks, 6,789 headings (generated in 412 ms)
Open (read, parse, first frame): 812 ms
Scroll top to bottom: 19.0 ms per frame at p95, worst 20.0 ms, 20 frames
Raw/WYSIWYG switch: 95.4 ms, 88.0 ms
Outline jump (2 headings): 6.0 ms average, worst 8.0 ms
Search \"lantern\" (12,345 hits): 38.2 ms
Typing (200 characters, key to painted frame): 2.1 ms median, 2.1 ms at p95
Peak memory: 312 MB
Whole test: 14.2 s
";
        assert_eq!(results.to_text(&system), expected);

        let partial = SpeedResults::default();
        assert!(!partial.complete());
        let debug = SystemInfo {
            release_build: false,
            ..system
        };
        let text = partial.to_text(&debug);
        assert!(text.contains("debug build: not representative"));
        assert!(text.contains("Open (read, parse, first frame): not measured"));
    }

    #[std_test]
    fn grouping_and_ms_format() {
        assert_eq!(group(0), "0");
        assert_eq!(group(999), "999");
        assert_eq!(group(1_000), "1,000");
        assert_eq!(group(1_234_567), "1,234,567");
        assert_eq!(ms(Duration::from_micros(1_250)), "1.2 ms");
        assert_eq!(ms(Duration::from_millis(250)), "250 ms");
    }

    #[std_test]
    fn memory_reads_on_supported_platforms() {
        if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            let mem = memory().expect("memory");
            assert!(mem.resident > 0 && mem.peak >= mem.resident);
        }
    }

    #[test]
    fn launch_sweep_removes_only_stale_run_folders_and_only_their_note() {
        let base = std::env::temp_dir().join(format!("litemark-st-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let now = std::time::SystemTime::now();
        let nanos = |age: std::time::Duration| {
            (now - age)
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        };
        let make = |name: String, with_note: bool| {
            let dir = base.join(name);
            std::fs::create_dir(&dir).unwrap();
            if with_note {
                write_new_note(&note_path_in(&dir), b"# note\n").unwrap();
            }
            dir
        };
        let hours = |h: u64| std::time::Duration::from_secs(h * 3600);
        let stale = make(format!("{DIR_PREFIX}42-{}-0", nanos(hours(3))), true);
        let fresh = make(
            format!(
                "{DIR_PREFIX}42-{}-1",
                nanos(std::time::Duration::from_secs(60))
            ),
            true,
        );
        let kept_copy = make(format!("{DIR_PREFIX}43-{}-0", nanos(hours(5))), true);
        std::fs::write(kept_copy.join("my copy.md"), "mine").unwrap();
        let other = make("litemark-speed-test-notes".into(), true);
        // A test from 2 hours ago whose LiteMark still runs, its note
        // perhaps still open in a tab.
        let live = make(format!("{DIR_PREFIX}7-{}-0", nanos(hours(2))), true);
        let alive = |pid: u32| pid == 7;
        let removed = remove_stale_run_dirs_with(&base, now, alive);
        assert_eq!(removed, 1);
        assert!(
            note_path_in(&live).exists(),
            "a running LiteMark's note went"
        );
        assert!(!stale.exists(), "a stale run folder stayed");
        assert!(
            note_path_in(&fresh).exists(),
            "a run in progress lost its note"
        );
        assert!(!note_path_in(&kept_copy).exists(), "the stale note stayed");
        assert!(kept_copy.join("my copy.md").exists(), "a user's file went");
        assert!(
            note_path_in(&other).exists(),
            "a folder of another name was touched"
        );
        #[cfg(unix)]
        {
            let target = make("elsewhere".into(), true);
            let link = base.join(format!("{DIR_PREFIX}44-{}-0", nanos(hours(9))));
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert_eq!(remove_stale_run_dirs_with(&base, now, alive), 0);
            assert!(note_path_in(&target).exists(), "the sweep followed a link");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn launch_sweep_keeps_a_stale_folder_of_a_process_that_still_runs() {
        assert!(process_alive(std::process::id()));
        // A process that has exited is not running.
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let gone = child.id();
        child.wait().unwrap();
        assert!(!process_alive(gone));

        let base = std::env::temp_dir().join(format!("litemark-st-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let now = std::time::SystemTime::now();
        let made = (now - std::time::Duration::from_secs(3 * 3600))
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let mine = base.join(format!("{DIR_PREFIX}{}-{made}-0", std::process::id()));
        std::fs::create_dir(&mine).unwrap();
        write_new_note(&note_path_in(&mine), b"# open in a tab\n").unwrap();
        let theirs = base.join(format!("{DIR_PREFIX}{gone}-{made}-1"));
        std::fs::create_dir(&theirs).unwrap();
        write_new_note(&note_path_in(&theirs), b"# left behind\n").unwrap();
        assert_eq!(remove_stale_run_dirs(&base, now), 1);
        assert!(note_path_in(&mine).exists(), "this window's test note went");
        assert!(!theirs.exists(), "a finished process's folder stayed");
        let _ = std::fs::remove_dir_all(&base);
    }
}
