//! Quick open (Ctrl+P): fuzzy matching on note names and full-text search
//! inside notes. Pure functions only; the pop-up and the file reads live in
//! the app.

use super::recent_notes::{recent_note_label, recent_note_label_parts};
use super::text_ops::Matcher;
use std::cmp::Ordering;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// Notes listed for a query, so a one-letter query doesn't build a huge list.
pub const MAX_NOTE_RESULTS: usize = 50;
/// Content hits kept over the whole workspace.
pub const MAX_CONTENT_HITS: usize = 200;
/// Content hits kept from one note, so a note that repeats the query
/// doesn't push every other note out of the list.
pub const MAX_HITS_PER_NOTE: usize = 3;
/// Largest note the content search reads: every note that can be opened.
pub const MAX_SEARCH_BYTES: u64 = crate::services::fs_service::MAX_NOTE_BYTES;
/// How many characters of a matching line are shown.
const SNIPPET_CHARS: usize = 140;
/// How many characters of context to keep before the first match.
const SNIPPET_LEAD_CHARS: usize = 40;

/// Which list the pop-up shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickMode {
    Notes,
    Contents,
}

impl QuickMode {
    pub fn toggled(self) -> Self {
        match self {
            QuickMode::Notes => QuickMode::Contents,
            QuickMode::Contents => QuickMode::Notes,
        }
    }
}

/// A note in the Notes list: what to show and what to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteHit {
    pub path: PathBuf,
    pub name: String,
    pub folder: String,
    /// Byte ranges of `name` the query matched.
    pub name_hits: Vec<Range<usize>>,
    /// Byte ranges of `folder` the query matched (only when the name alone
    /// didn't match).
    pub folder_hits: Vec<Range<usize>>,
}

/// How well a name matched, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tier {
    Prefix,
    WordStart,
    Subsequence,
    Path,
}

/// Case-folded `c`, with `\` read as `/` so a query typed with `/` matches
/// the folder paths Windows shows with `\`.
fn fold(c: char) -> char {
    if c == '\\' {
        return '/';
    }
    c.to_lowercase().next().unwrap_or(c)
}

fn is_word_start(chars: &[(usize, char)], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let prev = chars[i - 1].1;
    let cur = chars[i].1;
    !prev.is_alphanumeric() || (prev.is_lowercase() && cur.is_uppercase())
}

/// Match `query` (already folded) as a subsequence of `text`, starting no
/// earlier than char `from`. Returns the matched char indices. With
/// `boundaries`, after the first char each one is taken right next to the
/// previous one if it fits, else at the next word start, else wherever it
/// first appears.
fn subsequence_from(
    text: &[(usize, char)],
    query: &[char],
    from: usize,
    boundaries: bool,
) -> Option<Vec<usize>> {
    let mut found: Vec<usize> = Vec::with_capacity(query.len());
    let mut pos = from;
    for &q in query {
        let at = |i: usize| fold(text[i].1) == q;
        let mut pick = None;
        if boundaries && !found.is_empty() {
            if pos < text.len() && at(pos) {
                pick = Some(pos);
            } else {
                pick = (pos..text.len()).find(|&i| at(i) && is_word_start(text, i));
            }
        }
        let i = match pick {
            Some(i) => i,
            None => {
                pos + text[pos.min(text.len())..]
                    .iter()
                    .position(|&(_, c)| fold(c) == q)?
            }
        };
        found.push(i);
        pos = i + 1;
    }
    Some(found)
}

/// Merge matched char indices into byte ranges of `text`.
fn ranges_of(text: &[(usize, char)], matched: &[usize]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for &i in matched {
        let (start, c) = text[i];
        let end = start + c.len_utf8();
        match out.last_mut() {
            Some(last) if last.end == start => last.end = end,
            _ => out.push(start..end),
        }
    }
    out
}

/// Distance from the first to the last matched char: tighter is better.
fn span(matched: &[usize]) -> usize {
    match (matched.first(), matched.last()) {
        (Some(first), Some(last)) => last - first,
        _ => 0,
    }
}

struct NameMatch {
    #[cfg(test)]
    tier: Tier,
    name_hits: Vec<Range<usize>>,
    folder_hits: Vec<Range<usize>>,
}

fn match_name(name: &str, folder: &str, query: &[char]) -> Option<NameMatch> {
    let chars: Vec<(usize, char)> = name.char_indices().collect();
    if chars.len() >= query.len() && chars.iter().zip(query).all(|(&(_, c), &q)| fold(c) == q) {
        let matched: Vec<usize> = (0..query.len()).collect();
        return Some(NameMatch {
            #[cfg(test)]
            tier: Tier::Prefix,
            name_hits: ranges_of(&chars, &matched),
            folder_hits: Vec::new(),
        });
    }
    // The tightest match that begins at a word start.
    let word_best = (0..chars.len())
        .filter(|&i| is_word_start(&chars, i) && fold(chars[i].1) == query[0])
        .filter_map(|i| subsequence_from(&chars, query, i, true))
        .min_by_key(|m| span(m));
    if let Some(matched) = word_best {
        return Some(NameMatch {
            #[cfg(test)]
            tier: Tier::WordStart,
            name_hits: ranges_of(&chars, &matched),
            folder_hits: Vec::new(),
        });
    }
    if let Some(matched) = subsequence_from(&chars, query, 0, false) {
        return Some(NameMatch {
            #[cfg(test)]
            tier: Tier::Subsequence,
            name_hits: ranges_of(&chars, &matched),
            folder_hits: Vec::new(),
        });
    }
    // Last resort: the folder path followed by the name.
    let sep = "/";
    let full = format!("{folder}{sep}{name}");
    let full_chars: Vec<(usize, char)> = full.char_indices().collect();
    let matched = subsequence_from(&full_chars, query, 0, false)?;
    let ranges = ranges_of(&full_chars, &matched);
    let name_start = folder.len() + sep.len();
    let mut name_hits = Vec::new();
    let mut folder_hits = Vec::new();
    // A range can run across the separator into the name: split it there.
    for r in ranges {
        if r.start < folder.len() {
            folder_hits.push(r.start..r.end.min(folder.len()));
        }
        if r.end > name_start {
            name_hits.push(r.start.max(name_start) - name_start..r.end - name_start);
        }
    }
    Some(NameMatch {
        #[cfg(test)]
        tier: Tier::Path,
        name_hits,
        folder_hits,
    })
}

fn cmp_lowercase(a: &str, b: &str) -> Ordering {
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
}

fn is_word_start_chars(chars: &[char], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let prev = chars[i - 1];
    let cur = chars[i];
    !prev.is_alphanumeric() || (prev.is_lowercase() && cur.is_uppercase())
}

fn subsequence_span_chars(
    text: &[char],
    query: &[char],
    from: usize,
    boundaries: bool,
) -> Option<usize> {
    let mut first_ix = None;
    let mut last_ix = 0usize;
    let mut pos = from;
    for &q in query {
        let mut pick = None;
        if boundaries && first_ix.is_some() {
            if pos < text.len() && fold(text[pos]) == q {
                pick = Some(pos);
            } else {
                pick =
                    (pos..text.len()).find(|&i| fold(text[i]) == q && is_word_start_chars(text, i));
            }
        }
        let i = match pick {
            Some(i) => i,
            None => {
                pos + text[pos.min(text.len())..]
                    .iter()
                    .position(|&c| fold(c) == q)?
            }
        };
        if first_ix.is_none() {
            first_ix = Some(i);
        }
        last_ix = i;
        pos = i + 1;
    }
    first_ix.map(|first| last_ix - first)
}

fn score_name_with_scratch(
    name: &str,
    folder: &str,
    query: &[char],
    scratch: &mut Vec<char>,
) -> Option<(Tier, usize, usize)> {
    scratch.clear();
    scratch.extend(name.chars());
    let char_count = scratch.len();
    if char_count >= query.len() && scratch.iter().zip(query).all(|(&c, &q)| fold(c) == q) {
        return Some((Tier::Prefix, 0, char_count));
    }
    let word_best = (0..char_count)
        .filter(|&i| is_word_start_chars(scratch, i) && fold(scratch[i]) == query[0])
        .filter_map(|i| subsequence_span_chars(scratch, query, i, true))
        .min();
    if let Some(span) = word_best {
        return Some((Tier::WordStart, span, char_count));
    }
    if let Some(span) = subsequence_span_chars(scratch, query, 0, false) {
        return Some((Tier::Subsequence, span, char_count));
    }
    scratch.clear();
    scratch.extend(folder.chars());
    scratch.push('/');
    scratch.extend(name.chars());
    let span = subsequence_span_chars(scratch, query, 0, false)?;
    Some((Tier::Path, span, char_count))
}

/// The Notes list for `query`.
///
/// An empty query lists `recents` (newest first, as stored). Otherwise
/// every note in `files` whose name, or folder and name, contains the query
/// letters in order is listed: names that start with the query first, then
/// those with the match starting at a word, then any other match. Ties go
/// to the tighter match, then the shorter name. `workspace` is the folder
/// the shown folder paths are relative to.
#[cfg(test)]
pub fn match_notes(
    files: &[PathBuf],
    recents: &[PathBuf],
    workspace: &Path,
    query: &str,
    limit: usize,
) -> Vec<NoteHit> {
    match_notes_by(files, PathBuf::as_path, recents, workspace, query, limit)
}

/// Zero-clone variant of [`match_notes`] over arbitrary file records.
pub fn match_notes_by<'a, T>(
    files: &'a [T],
    path_of: impl Fn(&'a T) -> &'a Path,
    recents: &[PathBuf],
    workspace: &Path,
    query: &str,
    limit: usize,
) -> Vec<NoteHit> {
    let query: Vec<char> = query.trim().chars().map(fold).collect();
    if query.is_empty() {
        return recents
            .iter()
            .take(limit)
            .map(|path| {
                let (name, folder) = recent_note_label(path, workspace);
                NoteHit {
                    path: path.clone(),
                    name,
                    folder,
                    name_hits: Vec::new(),
                    folder_hits: Vec::new(),
                }
            })
            .collect();
    }
    if limit == 0 {
        return Vec::new();
    }
    let mut scratch: Vec<char> = Vec::with_capacity(64);
    let mut scored: Vec<(Tier, usize, usize, usize)> = files
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let path = path_of(item);
            let (name, folder) = recent_note_label_parts(path, workspace);
            let (tier, span, char_count) =
                score_name_with_scratch(&name, &folder, &query, &mut scratch)?;
            Some((tier, span, char_count, idx))
        })
        .collect();
    let order = |a: &(Tier, usize, usize, usize), b: &(Tier, usize, usize, usize)| {
        (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)).then_with(|| {
            let pa = path_of(&files[a.3]);
            let pb = path_of(&files[b.3]);
            let (na, _) = recent_note_label_parts(pa, workspace);
            let (nb, _) = recent_note_label_parts(pb, workspace);
            cmp_lowercase(&na, &nb).then_with(|| pa.cmp(pb))
        })
    };
    // Only `limit` rows are shown: partition them out in O(n), then sort
    // just those. The order is total, so the result is the same.
    if scored.len() > limit {
        scored.select_nth_unstable_by(limit - 1, order);
        scored.truncate(limit);
    }
    scored.sort_by(order);
    scored
        .into_iter()
        .filter_map(|(_, _, _, idx)| {
            let path = path_of(&files[idx]);
            let (name, folder) = recent_note_label(path, workspace);
            let m = match_name(&name, &folder, &query)?;
            Some(NoteHit {
                path: path.to_path_buf(),
                name,
                folder,
                name_hits: m.name_hits,
                folder_hits: m.folder_hits,
            })
        })
        .collect()
}

/// A line of a note that contains the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentHit {
    pub path: PathBuf,
    pub name: String,
    pub folder: String,
    /// 1-based.
    pub line: usize,
    /// Byte offset of the first match in the full line.
    pub col: usize,
    /// Byte length of the first match in the full line.
    pub len: usize,
    /// The line as shown: leading blanks dropped, long lines cut.
    pub snippet: String,
    /// Byte ranges of `snippet` the query matched.
    pub snippet_hits: Vec<Range<usize>>,
}

/// One line cut down for display, with the matches moved to fit it.
fn snippet(line: &str, first: Range<usize>, matcher: &Matcher) -> (String, Vec<Range<usize>>) {
    let line = line.trim_end_matches(['\r', '\n']);
    // Drop leading blanks, then (for a long line) text before the match.
    let prefix = &line[..first.start.min(line.len())];
    let mut start = prefix.len() - prefix.trim_start().len();
    let cut = prefix[start..].char_indices().rev().nth(SNIPPET_LEAD_CHARS);
    if let Some((i, ch)) = cut {
        start += i + ch.len_utf8();
    }
    let mut end = line.len();
    let mut cut_back = false;
    if let Some((i, _)) = line[start..].char_indices().nth(SNIPPET_CHARS) {
        end = start + i;
        cut_back = true;
    }
    let mut text = String::new();
    if cut.is_some() {
        text.push('…');
    }
    let shift = text.len();
    text.push_str(&line[start..end]);
    if cut_back {
        text.push('…');
    }
    // Continue from the first match, stopping at the visible excerpt.
    let mut ranges = Vec::new();
    let mut next = Some(first);
    while let Some(hit) = next {
        if hit.end > end {
            break;
        }
        ranges.push(hit.start - start + shift..hit.end - start + shift);
        next = matcher.next(&line[..end], hit.end);
    }
    (text, ranges)
}

/// Lines of `text` that contain `query` (ignoring case), at most `max`.
/// Line number (1-based), first match in the line, shown text and its highlights.
type LineMatch = (usize, Range<usize>, String, Vec<Range<usize>>);

fn lines_matching(text: &str, matcher: &Matcher, max: usize) -> Vec<LineMatch> {
    let mut out = Vec::new();
    if max == 0 || matcher.has_newline() {
        return out;
    }
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut counted_to = 0usize;
    let mut line_number = 1usize;
    while pos <= bytes.len() && out.len() < max {
        let Some(hit) = matcher.next(text, pos) else {
            break;
        };
        let line_start = memchr::memrchr(b'\n', &bytes[..hit.start]).map_or(0, |i| i + 1);
        let line_end =
            memchr::memchr(b'\n', &bytes[hit.end..]).map_or(bytes.len(), |i| hit.end + i);
        if line_start > counted_to {
            line_number += memchr::memchr_iter(b'\n', &bytes[counted_to..line_start]).count();
            counted_to = line_start;
        }
        let line = &text[line_start..line_end];
        let first = (hit.start - line_start)..(hit.end - line_start);
        let (shown, ranges) = snippet(line, first.clone(), matcher);
        out.push((line_number, first, shown, ranges));
        if line_end >= bytes.len() {
            break;
        }
        pos = line_end + 1;
    }
    out
}

/// Full-text search over `files`.
///
/// `read` gives a note's text, or `None` for one that can't be searched
/// (binary, too big, unreadable). Notes are searched in the order given; at
/// most `per_note` lines come from one note and `max_total` in all, after
/// which the search stops. `stop` is polled between notes so a superseded
/// search ends early.
pub fn search_contents<T: AsRef<str>>(
    files: &[PathBuf],
    workspace: &Path,
    query: &str,
    read: impl Fn(&Path) -> Option<T> + Sync,
    stop: impl Fn() -> bool + Sync,
    per_note: usize,
    max_total: usize,
) -> Vec<ContentHit> {
    let mut out = Vec::new();
    if per_note == 0 || max_total == 0 || files.is_empty() || stop() {
        return out;
    }
    let Some(matcher) = Matcher::new(query, false) else {
        return out;
    };
    let search =
        |path: &PathBuf| read(path).map(|text| lines_matching(text.as_ref(), &matcher, per_note));
    // A few workers pull note indices off a counter and fill one slot per
    // note; this thread takes the slots in the order given and applies the
    // caps, so the result is the same as a sequential search, with the
    // reading and matching overlapped and no thread spawned per note.
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, 8)
        .min(files.len());
    let lookahead = workers * 4;
    struct SearchState {
        slots: Vec<Option<Option<Vec<LineMatch>>>>,
        consumed: usize,
        stopped: bool,
    }
    let state = std::sync::Mutex::new(SearchState {
        slots: (0..files.len()).map(|_| None).collect(),
        consumed: 0,
        stopped: false,
    });
    let filled = std::sync::Condvar::new();
    let room = std::sync::Condvar::new();
    let next = std::sync::atomic::AtomicUsize::new(0);
    use std::sync::atomic::Ordering::Relaxed;
    std::thread::scope(|scope| {
        if workers > 1 {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        if stop() {
                            if let Ok(mut st) = state.lock() {
                                st.stopped = true;
                                filled.notify_all();
                                room.notify_all();
                            }
                            break;
                        }
                        let index = next.fetch_add(1, Relaxed);
                        let Some(path) = files.get(index) else { break };
                        // Stay within `lookahead` of the consumer so a quick
                        // `max_total` hit or cancellation doesn't read the
                        // rest of the workspace.
                        if let Ok(guard) = state.lock() {
                            let Ok(mut st) = room.wait_while(guard, |st| {
                                !st.stopped && index >= st.consumed + lookahead
                            }) else {
                                break;
                            };
                            if st.stopped {
                                break;
                            }
                            if stop() {
                                st.stopped = true;
                                filled.notify_all();
                                room.notify_all();
                                break;
                            }
                        } else {
                            break;
                        }
                        // A panicking reader must still fill its slot, or the
                        // consumer would wait for it forever.
                        let found =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| search(path)))
                                .unwrap_or(None);
                        if let Ok(mut st) = state.lock() {
                            st.slots[index] = Some(found);
                            if index == st.consumed {
                                filled.notify_one();
                            }
                        }
                    }
                });
            }
        }
        for (index, path) in files.iter().enumerate() {
            if out.len() >= max_total || stop() {
                break;
            }
            let lines = if workers > 1 {
                let Ok(guard) = state.lock() else { break };
                let Ok(mut st) =
                    filled.wait_while(guard, |st| !st.stopped && st.slots[index].is_none())
                else {
                    break;
                };
                if st.stopped && st.slots[index].is_none() {
                    break;
                }
                let lines = st.slots[index].take().flatten();
                st.consumed = index + 1;
                // All of them: waking one could pick a worker that must still
                // wait, and leave the one this thread needs asleep for good.
                room.notify_all();
                lines
            } else {
                search(path)
            };
            let Some(mut lines) = lines else {
                continue;
            };
            lines.truncate(per_note.min(max_total - out.len()));
            if lines.is_empty() {
                continue;
            }
            let (name, folder) = recent_note_label(path, workspace);
            for (line, first, snippet, snippet_hits) in lines {
                out.push(ContentHit {
                    path: path.clone(),
                    name: name.clone(),
                    folder: folder.clone(),
                    line,
                    col: first.start,
                    len: first.end - first.start,
                    snippet,
                    snippet_hits,
                });
            }
        }
        // Tell the workers to stop claiming notes; the scope joins them.
        if let Ok(mut st) = state.lock() {
            st.stopped = true;
            room.notify_all();
            filled.notify_all();
        }
    });
    out
}

/// Byte offset where 1-based `line` starts in `text` (the end of the text
/// when the note has fewer lines).
pub fn line_start_offset(text: &str, line: usize) -> usize {
    let mut offset = 0;
    for _ in 1..line {
        match text[offset..].find('\n') {
            Some(i) => offset += i + 1,
            None => return text.len(),
        }
    }
    offset
}

/// Step a list position by one, wrapping at both ends.
pub fn step_wrapping(current: usize, len: usize, down: bool) -> usize {
    if len == 0 {
        0
    } else if down {
        (current + 1) % len
    } else {
        (current + len - 1) % len
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        PathBuf::from("/ws")
    }

    fn files(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(|n| root().join(n)).collect()
    }

    fn names(hits: &[NoteHit]) -> Vec<&str> {
        hits.iter().map(|h| h.name.as_str()).collect()
    }

    #[test]
    fn prefix_beats_word_start_beats_subsequence() {
        let list = files(&[
            "xmeeting.md",
            "Team meeting.md",
            "meeting.md",
            "xmxexexting.md",
        ]);
        let hits = match_notes(&list, &[], &root(), "meet", 10);
        assert_eq!(
            names(&hits),
            vec![
                "meeting.md",
                "Team meeting.md",
                "xmeeting.md",
                "xmxexexting.md"
            ]
        );
    }

    #[test]
    fn word_start_means_after_a_separator_or_a_case_change() {
        let list = files(&["zzquarterplan.md", "q3-plan.md", "QuarterPlan.md"]);
        let hits = match_notes(&list, &[], &root(), "plan", 10);
        // `QuarterPlan` and `q3-plan` match at a word start; `zzquarterplan`
        // only inside a word.
        assert_eq!(names(&hits)[2], "zzquarterplan.md");
    }

    #[test]
    fn highlight_ranges_cover_the_matched_characters() {
        let list = files(&["Meeting Notes.md"]);
        let hits = match_notes(&list, &[], &root(), "meet", 10);
        assert_eq!(hits[0].name_hits, vec![0..4]);
        let hits = match_notes(&list, &[], &root(), "mn", 10);
        assert_eq!(hits[0].name_hits, vec![0..1, 8..9]);
        // Matching is case-insensitive and ranges are byte offsets.
        let list = files(&["Ünicode.md"]);
        let hits = match_notes(&list, &[], &root(), "ÜNI", 10);
        assert_eq!(hits[0].name_hits, vec![0..4]);
        let hits = match_notes(&list, &[], &root(), "ni", 10);
        assert_eq!(hits[0].name_hits, vec![2..4]);
    }

    #[test]
    fn folder_path_is_the_last_resort() {
        let list = vec![root().join("projects").join("a.md"), root().join("b.md")];
        let hits = match_notes(&list, &[], &root(), "proja", 10);
        assert_eq!(names(&hits), vec!["a.md"]);
        assert_eq!(hits[0].folder, "projects");
        assert_eq!(hits[0].folder_hits, vec![0..4]);
        assert_eq!(hits[0].name_hits, vec![0..1]);
    }

    #[test]
    fn a_slash_in_the_query_matches_a_backslash_in_the_folder() {
        // Folders read `a\b` on Windows; typing `a/b` must still find them.
        let mut hits = Vec::new();
        let folded: Vec<char> = "work/q/plan".chars().map(fold).collect();
        if let Some(m) = match_name("plan.md", "work\\q", &folded) {
            hits.push(m.tier);
        }
        assert_eq!(hits, vec![Tier::Path]);
    }

    #[test]
    fn a_path_match_across_the_separator_highlights_both_sides() {
        let list = vec![root().join("projects").join("alpha.md")];
        let hits = match_notes(&list, &[], &root(), "ts/al", 10);
        assert_eq!(names(&hits), vec!["alpha.md"]);
        assert_eq!(hits[0].folder_hits, vec![6..8]);
        assert_eq!(hits[0].name_hits, vec![0..2]);
    }

    #[test]
    fn tighter_then_shorter_wins_a_tie() {
        let list = files(&["a-long-name-b.md", "ab-long.md", "a-b.md"]);
        let hits = match_notes(&list, &[], &root(), "ab", 10);
        assert_eq!(
            names(&hits),
            vec!["ab-long.md", "a-b.md", "a-long-name-b.md"]
        );
    }

    #[test]
    fn batched_content_search_equals_a_sequential_one() {
        // 37 notes (not a multiple of any batch size); every third has
        // several matches, some are unreadable, and the caps bite.
        let names: Vec<String> = (0..37).map(|i| format!("n{i:02}.md")).collect();
        let list: Vec<PathBuf> = names.iter().map(|n| root().join(n)).collect();
        let text_of = |path: &Path| -> Option<String> {
            let i: usize = path.file_stem()?.to_str()?[1..].parse().ok()?;
            match i % 5 {
                4 => None,
                _ if i.is_multiple_of(3) => Some("Hit one\nx\nhit two\nHIT three\nhit four".into()),
                _ => Some(format!("line {i}\nno match here")),
            }
        };
        let matcher = Matcher::new("hit", false).unwrap();
        for (per_note, max_total) in [(3, 200), (2, 7), (1, 1), (4, 5), (3, 0)] {
            let got = search_contents(
                &list,
                &root(),
                "hit",
                text_of,
                || false,
                per_note,
                max_total,
            );
            // Reference: one note at a time, caps applied as notes come.
            let mut want: Vec<(PathBuf, usize)> = Vec::new();
            for path in &list {
                if want.len() >= max_total {
                    break;
                }
                let Some(text) = text_of(path) else { continue };
                let room = per_note.min(max_total - want.len());
                for (line, ..) in lines_matching(&text, &matcher, room) {
                    want.push((path.clone(), line));
                }
            }
            let got: Vec<(PathBuf, usize)> = got.into_iter().map(|h| (h.path, h.line)).collect();
            assert_eq!(got, want, "per_note {per_note} max_total {max_total}");
        }
    }

    /// `cargo test --release -- --ignored content_search_timing --nocapture`
    #[test]
    #[ignore]
    fn content_search_timing() {
        let dir = std::env::temp_dir().join(format!("litemark-qo-timing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let list: Vec<PathBuf> = (0..2000)
            .map(|i| {
                let p = dir.join(format!("n{i}.md"));
                std::fs::write(
                    &p,
                    format!(
                        "# Note {i}\n{}\nneedle {i}\n",
                        "lorem ipsum dolor sit amet\n".repeat(40)
                    ),
                )
                .unwrap();
                p
            })
            .collect();
        let read = |p: &Path| std::fs::read_to_string(p).ok();
        let matcher = Matcher::new("needle", false).unwrap();
        let t = std::time::Instant::now();
        let mut sequential = 0;
        for p in &list {
            if let Some(text) = read(p) {
                sequential += lines_matching(&text, &matcher, 3).len();
            }
        }
        let sequential_time = t.elapsed();
        let t = std::time::Instant::now();
        let pooled = search_contents(&list, &dir, "needle", read, || false, 3, usize::MAX).len();
        println!(
            "sequential {sequential_time:?} ({sequential} hits), pooled {:?} ({pooled} hits)",
            t.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ten 15 MB notes, the worst kind of folder for the search and the index:
    /// `cargo test --release -- --ignored big_note_scan_timing --nocapture`
    #[test]
    #[ignore]
    fn big_note_scan_timing() {
        use crate::model::note_links::{build_link_index_with_names, LinkIndex, NoteNames};
        use crate::services::fs_service::read_note_to_scan;
        let dir = std::env::temp_dir().join(format!("litemark-big-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let line = "Some **bold** text, a [link](https://example.com) and [[n1]] in it\n";
        let text = line.repeat(15_000_000 / line.len());
        let list: Vec<PathBuf> = (0..10).map(|i| dir.join(format!("n{i}.md"))).collect();
        for path in &list {
            std::fs::write(path, &text).unwrap();
        }
        drop(text);
        let peak = || crate::speed_test::memory().map(|m| m.peak);
        println!("before: peak {:?}", peak());
        let read = |p: &Path| read_note_to_scan(p, || false);
        let t = std::time::Instant::now();
        let hits = search_contents(&list, &dir, "not in there", read, || false, 3, 200).len();
        println!("search: {:?}, {hits} hits, peak {:?}", t.elapsed(), peak());
        let names = std::sync::Arc::new(NoteNames::new(list.iter().map(PathBuf::as_path)));
        let before = std::sync::Arc::new(LinkIndex::default());
        let t = std::time::Instant::now();
        let index = build_link_index_with_names(&list, &before, names, &Default::default(), read);
        println!("index: {:?}, peak {:?}", t.elapsed(), peak());
        assert!(!index.backlinks(&list[1]).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_query_lists_recents_in_order() {
        let list = files(&["a.md", "b.md", "c.md"]);
        let recents = vec![root().join("c.md"), root().join("a.md")];
        let hits = match_notes(&list, &recents, &root(), "  ", 10);
        assert_eq!(names(&hits), vec!["c.md", "a.md"]);
        assert!(hits[0].name_hits.is_empty());
        assert_eq!(hits[0].folder, "ws");
        assert!(match_notes(&list, &[], &root(), "", 10).is_empty());
    }

    #[test]
    fn note_results_are_capped() {
        let names: Vec<String> = (0..80).map(|i| format!("note{i}.md")).collect();
        let list: Vec<PathBuf> = names.iter().map(|n| root().join(n)).collect();
        assert_eq!(
            match_notes(&list, &[], &root(), "note", MAX_NOTE_RESULTS).len(),
            MAX_NOTE_RESULTS
        );
    }

    fn reader(text: &'static str) -> impl Fn(&Path) -> Option<String> {
        move |_| Some(text.to_string())
    }

    #[test]
    fn content_hits_carry_line_numbers_and_highlights() {
        let list = files(&["a.md"]);
        let hits = search_contents(
            &list,
            &root(),
            "beta",
            reader("alpha\n\n  Beta here\nlast BETA beta\n"),
            || false,
            10,
            10,
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].line, 3);
        assert_eq!(hits[0].snippet, "Beta here");
        assert_eq!(hits[0].snippet_hits, vec![0..4]);
        assert_eq!((hits[0].col, hits[0].len), (2, 4));
        assert_eq!(hits[1].line, 4);
        assert_eq!(hits[1].snippet_hits, vec![5..9, 10..14]);
        assert_eq!(hits[1].col, 5);
    }

    #[test]
    fn content_hits_are_capped_per_note_and_in_total() {
        let list = files(&["a.md", "b.md", "c.md"]);
        let many = "hit\nhit\nhit\nhit\nhit\n";
        let hits = search_contents(&list, &root(), "hit", reader(many), || false, 2, 100);
        assert_eq!(hits.len(), 6);
        assert_eq!(hits.iter().filter(|h| h.name == "a.md").count(), 2);
        let hits = search_contents(&list, &root(), "hit", reader(many), || false, 2, 5);
        assert_eq!(hits.len(), 5);
        assert_eq!(hits.last().unwrap().name, "c.md");
    }

    #[test]
    fn unreadable_notes_are_skipped_and_stop_ends_early() {
        let list = files(&["bin.md", "ok.md"]);
        let read = |p: &Path| (p.file_name().unwrap() == "ok.md").then(|| "needle".to_string());
        let hits = search_contents(&list, &root(), "needle", read, || false, 3, 10);
        assert_eq!(names_of(&hits), vec!["ok.md"]);
        let hits = search_contents(&list, &root(), "needle", read, || true, 3, 10);
        assert!(hits.is_empty());
        assert!(search_contents(&list, &root(), "", read, || false, 3, 10).is_empty());
    }

    fn names_of(hits: &[ContentHit]) -> Vec<&str> {
        hits.iter().map(|h| h.name.as_str()).collect()
    }

    #[test]
    fn long_lines_are_cut_around_the_match() {
        let line = format!("{}needle{}", "x".repeat(300), "y".repeat(300));
        let (shown, ranges) = snippet(&line, 300..306, &Matcher::new("needle", false).unwrap());
        assert!(shown.starts_with('…') && shown.ends_with('…'));
        assert_eq!(&shown[ranges[0].clone()], "needle");
        assert!(shown.chars().count() < 200);
    }

    #[test]
    fn workspace_search_highlights_only_the_visible_part_of_a_dense_line() {
        let text = "x".repeat(MAX_SEARCH_BYTES as usize);
        let hits = lines_matching(&text, &Matcher::new("x", false).unwrap(), 3);
        assert_eq!(hits.len(), 1);
        let (line, first, shown, highlights) = &hits[0];
        assert_eq!(*line, 1);
        assert_eq!(*first, 0..1);
        assert_eq!(shown, &format!("{}…", "x".repeat(SNIPPET_CHARS)));
        assert_eq!(highlights.len(), SNIPPET_CHARS);
        assert!(highlights.iter().enumerate().all(|(i, h)| *h == (i..i + 1)));
    }

    #[test]
    fn line_start_offset_finds_lines() {
        let text = "one\ntwo\nthree";
        assert_eq!(line_start_offset(text, 1), 0);
        assert_eq!(line_start_offset(text, 2), 4);
        assert_eq!(line_start_offset(text, 3), 8);
        assert_eq!(line_start_offset(text, 9), text.len());
    }

    #[test]
    fn stepping_wraps_both_ways() {
        assert_eq!(step_wrapping(2, 3, true), 0);
        assert_eq!(step_wrapping(0, 3, false), 2);
        assert_eq!(step_wrapping(0, 0, true), 0);
    }

    #[test]
    fn search_contents_bounds_worker_lookahead_when_max_total_is_hit() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ws = PathBuf::from("/ws");
        let files: Vec<PathBuf> = (0..1000).map(|i| ws.join(format!("n{i:04}.md"))).collect();
        let reads = AtomicUsize::new(0);
        let hits = search_contents(
            &files,
            &ws,
            "needle",
            |path| {
                reads.fetch_add(1, Ordering::Relaxed);
                if path.ends_with("n0000.md") {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    Some("needle line\n".to_string())
                } else {
                    Some("nothing\n".to_string())
                }
            },
            || false,
            1,
            1,
        );
        assert_eq!(hits.len(), 1);
        let total_reads = reads.load(Ordering::Relaxed);
        // Bounded to `workers * 4` (<= 32) instead of reading all 1,000 files.
        assert!(total_reads <= 64, "workers read {total_reads}/1000 files");
    }

    #[test]
    #[ignore = "timing"]
    fn plan_fix_bench_search_contents_lookahead() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ws = PathBuf::from("/ws");
        let files: Vec<PathBuf> = (0..1000).map(|i| ws.join(format!("n{i:04}.md"))).collect();
        let reads = AtomicUsize::new(0);
        let hits = search_contents(
            &files,
            &ws,
            "needle",
            |path| {
                reads.fetch_add(1, Ordering::Relaxed);
                if path.ends_with("n0000.md") {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    Some("needle line 1\nneedle line 2\n".to_string())
                } else {
                    Some("no match here\n".to_string())
                }
            },
            || false,
            1,
            1,
        );
        let total_reads = reads.load(Ordering::Relaxed);
        println!(
            "[B5b-quick_open] max_total=1 (matched file #0 after 5ms): hits={}, files_read={total_reads}/1000",
            hits.len()
        );
        assert_eq!(hits.len(), 1);
    }
}
