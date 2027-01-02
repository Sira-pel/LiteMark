//! Crash recovery for unsaved edits.
//!
//! While a note has unsaved changes, a copy of its text is kept in
//! `<config>/litemark/drafts/<id>.json`. A draft is written a moment after
//! typing stops and removed once the note is saved, discarded or closed, so
//! after a normal exit the folder is empty. Whatever is left there at the
//! next start was cut short by a crash, a kill or a power cut, and comes
//! back as an unsaved tab (see [`decide`]).
//!
//! Drafts are written on one background thread, in the order they were
//! queued, so a write and a removal of the same draft never race.

use crate::model::DiskVersion;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

/// Format of the files written today. A file with another version is left
/// alone, so a newer LiteMark's drafts survive running an older one.
const DRAFT_FORMAT: u32 = 1;

/// The file a note was based on, identified by a hash that stays the same
/// across runs and versions of the app (unlike [`DiskVersion`], whose hash
/// is only stable within one run).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftBase {
    pub len: u64,
    pub hash: u64,
}

impl DraftBase {
    pub fn of(bytes: &[u8]) -> Self {
        Self {
            len: bytes.len() as u64,
            hash: fnv1a(bytes),
        }
    }
}

const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0100_0000_01b3;

#[inline]
fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV1A_PRIME);
    }
    hash
}

/// 64-bit FNV-1a. Fixed by its definition, so drafts written by one build
/// still match files read by another.
fn fnv1a(bytes: &[u8]) -> u64 {
    fnv1a_update(FNV1A_OFFSET_BASIS, bytes)
}

/// One saved draft, as stored on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftRecord {
    pub format: u32,
    /// The tab's title, e.g. `meeting.md` or `Untitled-3.md`.
    pub title: String,
    /// The note's file; `None` for a note that was never saved, or whose
    /// file name isn't text.
    #[serde(serialize_with = "crate::model::settings::text_path")]
    pub path: Option<PathBuf>,
    /// The unsaved text, without the byte order mark.
    pub text: String,
    pub has_bom: bool,
    /// The file as the tab last read or saved it. `None` when that is not
    /// known, which makes recovery keep the draft as a separate copy.
    pub base: Option<DraftBase>,
    /// Seconds since the Unix epoch when the draft was written.
    pub saved_at: u64,
}

impl DraftRecord {
    /// True when `disk` equals this draft's on-disk bytes (including any UTF-8 BOM),
    /// without allocating a copy of `self.text`.
    pub fn matches_disk_bytes(&self, disk: &[u8]) -> bool {
        if self.has_bom {
            const BOM: &[u8] = "\u{feff}".as_bytes();
            disk.strip_prefix(BOM) == Some(self.text.as_bytes())
        } else {
            disk == self.text.as_bytes()
        }
    }
}

/// A tab's unsaved state, handed to the writer. The writer works out the
/// [`DraftBase`] itself from the file on disk, off the UI thread.
#[derive(Debug, Clone)]
pub struct DraftSnapshot {
    pub title: String,
    pub path: Option<PathBuf>,
    pub text: String,
    pub has_bom: bool,
    /// What the tab last read or wrote, as compared within this run.
    pub disk_version: Option<DiskVersion>,
}

/// What to do with a draft found at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// The file already holds the draft's text (the save landed but the
    /// app stopped before removing the draft): nothing to recover.
    Drop,
    /// The file is as the draft found it: reopen the note with the draft's
    /// text as unsaved edits.
    Restore,
    /// The file changed, is gone, or the note never had one: open the
    /// draft as a new untitled note, leaving any file untouched.
    Copy,
}

/// Decide what to do with `draft`, given the bytes of its file now
/// (`None` when it has no file or it can't be read).
pub fn decide(draft: &DraftRecord, disk: Option<&[u8]>) -> Recovery {
    let (Some(_), Some(disk)) = (&draft.path, disk) else {
        return Recovery::Copy;
    };
    if draft.matches_disk_bytes(disk) {
        return Recovery::Drop;
    }
    if draft.base == Some(DraftBase::of(disk)) {
        Recovery::Restore
    } else {
        Recovery::Copy
    }
}

/// Title for a draft opened as a separate copy: `meeting.md` becomes
/// `meeting (recovered).md`. A note that never had a file keeps its title.
pub fn copy_title(draft: &DraftRecord) -> String {
    if draft.path.is_none() {
        return draft.title.clone();
    }
    let path = Path::new(&draft.title);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| draft.title.clone());
    match path.extension() {
        Some(ext) => format!("{stem} (recovered).{}", ext.to_string_lossy()),
        None => format!("{stem} (recovered)"),
    }
}

/// Where drafts live: `<config>/litemark/drafts`.
pub fn default_drafts_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|base| base.join("litemark").join("drafts"))
}

/// A new id for a draft, unique across runs.
pub fn new_draft_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:x}-{}-{n}", std::process::id())
}

fn draft_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

/// Every readable draft in `dir`, oldest first. Files that can't be read
/// or parsed, or that a newer LiteMark wrote, are skipped and left alone.
pub fn load_drafts(dir: &Path) -> Vec<(String, DraftRecord)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut drafts: Vec<(String, DraftRecord)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if is_left_over(&entry) {
                let _ = std::fs::remove_file(&path);
                return None;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_string();
            let bytes = super::fs_service::read_regular(&path, u64::MAX).ok()?;
            let record: DraftRecord = serde_json::from_slice(&bytes).ok()?;
            (record.format == DRAFT_FORMAT).then_some((id, record))
        })
        .collect();
    drafts.sort_by(|a, b| a.1.saved_at.cmp(&b.1.saved_at).then(a.0.cmp(&b.0)));
    drafts
}

/// A temporary file from a draft write that a crash or a power cut stopped.
/// It holds part of a note and nothing reads it. One from the last day may
/// still be in use.
fn is_left_over(entry: &std::fs::DirEntry) -> bool {
    const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    let name = entry.file_name();
    name.to_string_lossy()
        .ends_with(super::fs_service::TEMP_SUFFIX)
        && entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > DAY))
}

/// Write one draft, replacing any earlier version of it.
pub fn write_draft(dir: &Path, id: &str, record: &DraftRecord) -> std::io::Result<()> {
    use std::io::Write;
    create_private_dir(dir)?;
    super::fs_service::atomic_save_with(&draft_path(dir, id), &mut |file| {
        let mut writer = std::io::BufWriter::with_capacity(64 * 1024, file);
        serde_json::to_writer(&mut writer, record).map_err(std::io::Error::other)?;
        writer.flush()
    })
}

/// Create `dir` (and any missing parents) so only this user can enter it,
/// and tighten it if an earlier version left it open to others. Drafts are
/// copies of notes, and a note may sit in a private folder while the config
/// folder is readable by other accounts on the machine.
///
/// Only creating the folder can fail. If the system refuses to tighten an
/// existing folder (another owner, a read-only or non-Unix file system),
/// that is logged once and drafts keep saving, as they did before.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        create_private_dir_with(dir, &mut |path, perms| {
            std::fs::set_permissions(path, perms)
        })
    }
    #[cfg(not(unix))]
    {
        // The per-user application data folder is already private.
        std::fs::create_dir_all(dir)
    }
}

#[cfg(unix)]
fn create_private_dir_with(
    dir: &Path,
    set_permissions: &mut dyn FnMut(&Path, std::fs::Permissions) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let tightened = std::fs::metadata(dir).and_then(|meta| {
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 == 0 {
            return Ok(());
        }
        set_permissions(dir, std::fs::Permissions::from_mode(mode & 0o700))
    });
    if let Err(err) = tightened {
        if !WARNED.swap(true, Ordering::Relaxed) {
            eprintln!(
                "litemark: couldn't make {} private, drafts still saved there: {err}",
                dir.display()
            );
        }
    }
    Ok(())
}

/// Remove one draft. One that is already gone is not an error.
pub fn remove_draft(dir: &Path, id: &str) -> std::io::Result<()> {
    match std::fs::remove_file(draft_path(dir, id)) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// Writes and removes drafts on a background thread so the disk never
/// blocks typing. Operations queued while a write runs are coalesced on the
/// caller's side: for each draft only the newest snapshot or removal is kept
/// in memory, so a stalled disk cannot pile up full copies of a large note.
pub struct DraftWriter {
    active: bool,
    shared: Arc<(Mutex<WriterState>, std::sync::Condvar)>,
}

/// Shared queue and write outcomes between the UI and the writer thread.
#[derive(Default)]
struct WriterState {
    /// Latest queued write (`Some`) or removal (`None`) per draft id.
    pending: HashMap<String, Option<Box<DraftSnapshot>>>,
    /// Draft ids in the order they first entered `pending`.
    order: std::collections::VecDeque<String>,
    /// Callers waiting in `flush` for everything queued before them.
    acks: Vec<mpsc::Sender<()>>,
    /// True while the background thread is carrying out a batch of writes.
    writing: bool,
    /// Set when `DraftWriter` is dropped so the thread exits after draining.
    closed: bool,
    /// The latest error, write or removal.
    error: Option<String>,
    /// Drafts whose latest write failed.
    unwritten: HashSet<String>,
}

impl Drop for DraftWriter {
    fn drop(&mut self) {
        if self.active {
            let (lock, cond) = &*self.shared;
            if let Ok(mut state) = lock.lock() {
                state.closed = true;
                cond.notify_one();
            }
        }
    }
}

impl DraftWriter {
    /// Start the writer for `dir`. With `None` (tests, or no config folder)
    /// nothing is ever written.
    pub fn spawn(dir: Option<PathBuf>) -> Self {
        let shared = Arc::new((
            Mutex::new(WriterState::default()),
            std::sync::Condvar::new(),
        ));
        let Some(dir) = dir else {
            return Self {
                active: false,
                shared,
            };
        };
        let worker_shared = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("draft-writer".into())
            .spawn(move || run_writer(&dir, &worker_shared));
        if spawned.is_err() {
            eprintln!("litemark: could not start the draft writer thread");
            return Self {
                active: false,
                shared,
            };
        }
        Self {
            active: true,
            shared,
        }
    }

    /// A writer that does nothing until the returned function is called, as
    /// when the disk doesn't answer.
    #[cfg(test)]
    pub fn stalled(dir: PathBuf) -> (Self, impl FnOnce()) {
        let shared = Arc::new((
            Mutex::new(WriterState::default()),
            std::sync::Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let go = move || {
            std::thread::spawn(move || run_writer(&dir, &worker_shared));
        };
        (
            Self {
                active: true,
                shared,
            },
            go,
        )
    }

    /// Queue the draft `id` to be written with `snapshot`.
    pub fn write(&self, id: &str, snapshot: DraftSnapshot) {
        if !self.active {
            return;
        }
        let (lock, cond) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            if !state.pending.contains_key(id) {
                state.order.push_back(id.to_string());
            }
            state
                .pending
                .insert(id.to_string(), Some(Box::new(snapshot)));
            cond.notify_one();
        }
    }

    /// Queue the draft `id` to be removed.
    pub fn remove(&self, id: &str) {
        if !self.active {
            return;
        }
        let (lock, cond) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            if !state.pending.contains_key(id) {
                state.order.push_back(id.to_string());
            }
            state.pending.insert(id.to_string(), None);
            cond.notify_one();
        }
    }

    /// Wait (up to a few seconds) until everything queued is done.
    pub fn flush(&self) {
        if !self.active {
            return;
        }
        let (ack, done) = mpsc::channel();
        let (lock, cond) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            state.acks.push(ack);
            cond.notify_one();
        } else {
            return;
        }
        let _ = done.recv_timeout(std::time::Duration::from_secs(5));
    }

    /// The latest write error since the last call, once.
    pub fn take_error(&self) -> Option<String> {
        self.shared.0.lock().ok()?.error.take()
    }

    /// Whether any draft's latest write failed.
    pub fn has_unwritten(&self) -> bool {
        self.shared
            .0
            .lock()
            .is_ok_and(|state| !state.unwritten.is_empty())
    }

    /// Whether a queued write is still waiting or running (a stalled disk).
    pub fn is_writing(&self) -> bool {
        self.shared
            .0
            .lock()
            .is_ok_and(|state| state.writing || state.pending.values().any(Option::is_some))
    }

    /// The drafts whose latest write failed, once: write them again.
    pub fn take_unwritten(&self) -> HashSet<String> {
        self.shared
            .0
            .lock()
            .map(|mut state| std::mem::take(&mut state.unwritten))
            .unwrap_or_default()
    }
}

/// The base of a draft's file, cached per draft until the tab's view of the
/// file changes, so the file is read once per save rather than once per
/// draft write.
type BaseCache = HashMap<String, (Option<PathBuf>, Option<DiskVersion>, Option<DraftBase>)>;

fn run_writer(dir: &Path, shared: &(Mutex<WriterState>, std::sync::Condvar)) {
    let mut bases: BaseCache = HashMap::new();
    let (lock, cond) = shared;
    loop {
        let (order, mut latest, acks) = {
            let Ok(mut state) = lock.lock() else {
                return;
            };
            while state.pending.is_empty() && state.acks.is_empty() && !state.closed {
                let Ok(guard) = cond.wait(state) else {
                    return;
                };
                state = guard;
            }
            if state.pending.is_empty() && state.acks.is_empty() && state.closed {
                return;
            }
            let order = std::mem::take(&mut state.order);
            let latest = std::mem::take(&mut state.pending);
            let acks = std::mem::take(&mut state.acks);
            state.writing = latest.values().any(Option::is_some);
            (order, latest, acks)
        };
        for id in order {
            let snapshot = latest.remove(&id).flatten();
            let is_write = snapshot.is_some();
            let result = match snapshot {
                Some(snap) => {
                    let base = base_for(&mut bases, &id, &snap);
                    let record = DraftRecord {
                        format: DRAFT_FORMAT,
                        title: snap.title,
                        path: snap.path,
                        text: snap.text,
                        has_bom: snap.has_bom,
                        base,
                        saved_at: super::unix_now(),
                    };
                    write_draft(dir, &id, &record)
                }
                None => {
                    bases.remove(&id);
                    remove_draft(dir, &id)
                }
            };
            if let Ok(mut state) = lock.lock() {
                state.unwritten.remove(&id);
                if let Err(err) = result {
                    state.error = Some(err.to_string());
                    if is_write {
                        state.unwritten.insert(id);
                    }
                }
            }
        }
        if let Ok(mut state) = lock.lock() {
            state.writing = false;
        }
        for ack in acks {
            let _ = ack.send(());
        }
    }
}

/// Stream `path` in 64 KiB chunks to verify it still matches `seen` and compute
/// its [`DraftBase`] in a single pass without holding the whole file in RAM.
fn stream_draft_base(path: &Path, seen: &DiskVersion) -> Option<DraftBase> {
    use std::io::Read;
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() != seen.len {
        return None;
    }
    let mut file = super::fs_service::open_regular(path).ok()?;
    let mut content_hasher = crate::model::ContentHasher::new(seen.len);
    let mut fnv = FNV1A_OFFSET_BASIS;
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        total += n as u64;
        if total > seen.len {
            return None;
        }
        let chunk = &buf[..n];
        content_hasher.update(chunk);
        fnv = fnv1a_update(fnv, chunk);
    }
    if total == seen.len && content_hasher.finish() == seen.content_hash {
        Some(DraftBase {
            len: total,
            hash: fnv,
        })
    } else {
        None
    }
}

/// The [`DraftBase`] of the file `snap` was based on: the file on disk, if
/// it still matches what the tab last read or wrote. If another program
/// already changed it, the base is unknown (`None`).
fn base_for(bases: &mut BaseCache, id: &str, snap: &DraftSnapshot) -> Option<DraftBase> {
    if let Some((path, version, base)) = bases.get(id) {
        if *path == snap.path && *version == snap.disk_version {
            return *base;
        }
    }
    let base = match (&snap.path, &snap.disk_version) {
        (Some(path), Some(seen)) => stream_draft_base(path, seen),
        _ => None,
    };
    bases.insert(
        id.to_string(),
        (snap.path.clone(), snap.disk_version.clone(), base),
    );
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "litemark-drafts-{name}-{}-{}",
            std::process::id(),
            new_draft_id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn drafts_folder_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let root = temp_dir("private");

        // A new folder, parents included, is created closed to others.
        let fresh = root.join("litemark").join("drafts");
        write_draft(&fresh, "a", &record(None, "secret", None)).unwrap();
        assert_eq!(mode(&fresh), 0o700);
        assert_eq!(mode(fresh.parent().unwrap()), 0o700);

        // One an older version left open is tightened on the next write.
        let old = root.join("old");
        std::fs::create_dir(&old).unwrap();
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_draft(&old, "b", &record(None, "secret", None)).unwrap();
        assert_eq!(mode(&old), 0o700);
        assert_eq!(load_drafts(&old).len(), 1);

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn drafts_still_save_when_the_folder_cannot_be_made_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir("chmod-refused");
        let open = root.join("drafts");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut refuse = |_: &Path, _: std::fs::Permissions| -> std::io::Result<()> {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        };
        create_private_dir_with(&open, &mut refuse).unwrap();
        // Left as it was, and still usable for drafts.
        assert_eq!(
            std::fs::metadata(&open).unwrap().permissions().mode() & 0o777,
            0o755
        );
        write_draft(&open, "c", &record(None, "kept", None)).unwrap();
        assert_eq!(load_drafts(&open).len(), 1);

        std::fs::remove_dir_all(&root).unwrap();
    }

    fn record(path: Option<PathBuf>, text: &str, base: Option<&[u8]>) -> DraftRecord {
        DraftRecord {
            format: DRAFT_FORMAT,
            title: "meeting.md".into(),
            path,
            text: text.into(),
            has_bom: false,
            base: base.map(DraftBase::of),
            saved_at: 1,
        }
    }

    #[test]
    fn a_draft_write_cut_short_is_cleaned_up_later() {
        let dir = temp_dir("leftover");
        let day_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(25 * 60 * 60);
        let make = |name: &str, old: bool| {
            let file = std::fs::File::create(dir.join(name)).unwrap();
            if old {
                file.set_modified(day_ago).unwrap();
            }
        };
        make(".00000000000000aa.litemark-tmp", true);
        make(".00000000000000bb.litemark-tmp", false);
        make("unreadable.json", true);
        assert!(load_drafts(&dir).is_empty());
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, [".00000000000000bb.litemark-tmp", "unreadable.json"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fnv1a_is_the_published_function() {
        // Reference values for 64-bit FNV-1a.
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[cfg(unix)]
    #[test]
    fn a_draft_whose_file_name_is_not_text_is_still_saved() {
        use std::os::unix::ffi::OsStringExt;
        let dir = temp_dir("odd-name");
        let name = std::ffi::OsString::from_vec(b"caf\xe9.md".to_vec());
        write_draft(&dir, "a", &record(Some(dir.join(name)), "typed", None)).unwrap();
        let loaded = load_drafts(&dir);
        assert_eq!(loaded, [("a".to_string(), record(None, "typed", None))]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drafts_round_trip_through_the_folder() {
        let dir = temp_dir("roundtrip");
        let first = record(Some(dir.join("a.md")), "hello\n", Some(b"old"));
        let mut second = record(None, "untitled text", None);
        second.title = "Untitled-2.md".into();
        second.has_bom = true;
        second.saved_at = 2;
        write_draft(&dir, "b", &second).unwrap();
        write_draft(&dir, "a", &first).unwrap();
        // Junk and other files are skipped.
        std::fs::write(dir.join("junk.json"), "not json").unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();

        let loaded = load_drafts(&dir);
        assert_eq!(
            loaded,
            vec![("a".to_string(), first), ("b".to_string(), second)]
        );

        remove_draft(&dir, "a").unwrap();
        remove_draft(&dir, "a").unwrap(); // already gone: fine
        assert_eq!(load_drafts(&dir).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drafts_from_a_newer_format_are_left_alone() {
        let dir = temp_dir("format");
        let mut newer = record(None, "x", None);
        newer.format = DRAFT_FORMAT + 1;
        write_draft(&dir, "n", &newer).unwrap();
        assert!(load_drafts(&dir).is_empty());
        assert!(dir.join("n.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unchanged_file_restores_the_draft_into_the_note() {
        let draft = record(Some("m.md".into()), "edited", Some(b"original"));
        assert_eq!(decide(&draft, Some(b"original")), Recovery::Restore);
    }

    #[test]
    fn changed_file_keeps_the_draft_as_a_copy() {
        let draft = record(Some("m.md".into()), "edited", Some(b"original"));
        assert_eq!(decide(&draft, Some(b"changed elsewhere")), Recovery::Copy);
        // An unknown base never overwrites the note either.
        let unknown = record(Some("m.md".into()), "edited", None);
        assert_eq!(decide(&unknown, Some(b"original")), Recovery::Copy);
    }

    #[test]
    fn missing_file_or_untitled_note_comes_back_as_a_copy() {
        let draft = record(Some("m.md".into()), "edited", Some(b"original"));
        assert_eq!(decide(&draft, None), Recovery::Copy);
        let untitled = record(None, "edited", None);
        assert_eq!(decide(&untitled, Some(b"edited")), Recovery::Copy);
    }

    #[test]
    fn draft_already_saved_is_dropped() {
        let draft = record(Some("m.md".into()), "edited", Some(b"original"));
        assert_eq!(decide(&draft, Some(b"edited")), Recovery::Drop);
        let mut bom = draft.clone();
        bom.has_bom = true;
        assert_eq!(
            decide(&bom, Some("\u{feff}edited".as_bytes())),
            Recovery::Drop
        );
    }

    #[test]
    fn copies_are_titled_as_recovered() {
        let draft = record(Some("m.md".into()), "x", None);
        assert_eq!(copy_title(&draft), "meeting (recovered).md");
        let mut untitled = record(None, "x", None);
        untitled.title = "Untitled-4.md".into();
        assert_eq!(copy_title(&untitled), "Untitled-4.md");
    }

    #[test]
    fn writer_records_the_base_only_when_the_file_matches() {
        let dir = temp_dir("writer");
        let note = dir.join("note.md");
        std::fs::write(&note, "on disk").unwrap();
        let writer = DraftWriter::spawn(Some(dir.join("drafts")));

        let snap = |seen: &[u8]| DraftSnapshot {
            title: "note.md".into(),
            path: Some(note.clone()),
            text: "typed".into(),
            has_bom: false,
            disk_version: Some(DiskVersion::from_bytes(seen)),
        };
        writer.write("same", snap(b"on disk"));
        writer.write("stale", snap(b"something else"));
        writer.flush();
        let drafts: HashMap<_, _> = load_drafts(&dir.join("drafts")).into_iter().collect();
        assert_eq!(drafts["same"].base, Some(DraftBase::of(b"on disk")));
        assert_eq!(drafts["stale"].base, None);

        // A write followed by a removal in one batch leaves nothing.
        writer.write("gone", snap(b"on disk"));
        writer.remove("gone");
        writer.remove("same");
        writer.flush();
        let left: Vec<String> = load_drafts(&dir.join("drafts"))
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(left, vec!["stale".to_string()]);
        assert!(writer.take_error().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writer_without_a_folder_writes_nothing() {
        let writer = DraftWriter::spawn(None);
        writer.write(
            "x",
            DraftSnapshot {
                title: "a.md".into(),
                path: None,
                text: "t".into(),
                has_bom: false,
                disk_version: None,
            },
        );
        writer.flush();
        assert!(writer.take_error().is_none());
    }

    #[test]
    fn stalled_writer_coalesces_repeated_writes_on_producer_side() {
        let dir = temp_dir("coalesce-producer");
        let (writer, go) = DraftWriter::stalled(dir.clone());
        for i in 0..20 {
            writer.write(
                "tab-1",
                DraftSnapshot {
                    title: "big.md".into(),
                    path: None,
                    text: format!("rev-{i}"),
                    has_bom: false,
                    disk_version: None,
                },
            );
        }
        {
            let state = writer.shared.0.lock().unwrap();
            assert_eq!(state.pending.len(), 1);
            assert_eq!(state.order.len(), 1);
            assert_eq!(state.pending["tab-1"].as_ref().unwrap().text, "rev-19");
        }
        go();
        writer.flush();
        let drafts = load_drafts(&dir);
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].1.text, "rev-19");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "timing"]
    fn plan_fix_bench_drafts_stalled_rss() {
        let rss_kib = || -> Option<u64> {
            let status = std::fs::read_to_string("/proc/self/status").ok()?;
            status.lines().find_map(|line| {
                let rest = line.strip_prefix("VmRSS:")?;
                rest.split_whitespace().next()?.parse().ok()
            })
        };
        let dir = temp_dir("bench-stalled");
        let (writer, go) = DraftWriter::stalled(dir.clone());
        let rss_before = rss_kib().unwrap_or(0);
        for i in 0..20 {
            writer.write(
                "tab-1",
                DraftSnapshot {
                    title: "big.md".into(),
                    path: None,
                    text: format!("{i}{}", "a".repeat(2 * 1024 * 1024)),
                    has_bom: false,
                    disk_version: None,
                },
            );
        }
        let rss_queued = rss_kib().unwrap_or(0);
        let pending_len = writer.shared.0.lock().unwrap().pending.len();
        go();
        writer.flush();
        let rss_after = rss_kib().unwrap_or(0);
        let _ = std::fs::remove_dir_all(&dir);
        println!(
            "[A4-drafts] 20 x 2MB stalled writes: pending={pending_len}, rss_before={rss_before} KiB, rss_queued={rss_queued} KiB (+{} MiB), rss_after={rss_after} KiB",
            rss_queued.saturating_sub(rss_before) / 1024
        );
        assert_eq!(pending_len, 1);
    }
}
