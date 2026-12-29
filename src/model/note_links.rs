//! Links between notes: the links a note writes to other notes, and the
//! index that answers "which notes link here" for the backlinks list.
//!
//! Notes stay plain Markdown. A link is either a normal Markdown link to a
//! relative path (`[Meeting](sub/meeting.md#decisions)`, or a reference
//! definition `[m]: sub/meeting.md`) or a wiki link (`[[Meeting]]`,
//! `[[Meeting#Decisions]]`, `[[Meeting|the meeting]]`) as other note apps
//! write them. Links inside code are ignored.
//!
//! Pure functions and data only: the app reads the files on a background
//! thread and keeps the index.

use crate::fxhash::FxHashMap;
use crate::markdown::engine::is_escaped_at;
use crate::markdown::image::{has_url_scheme, percent_decode};
use crate::model::FileType;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

/// Characters of the line shown around a link in the backlinks list.
const SNIPPET_CHARS: usize = 120;
/// Characters of context kept before the link when the line is long.
const SNIPPET_LEAD_CHARS: usize = 30;
/// Backlinks kept for one note, so a note everything links to doesn't
/// build a huge list.
pub const MAX_BACKLINKS: usize = 200;
/// Links kept from one note. The index stays in memory, so a huge note that
/// is nothing but links must not fill it.
pub const MAX_LINKS_PER_NOTE: usize = 50_000;

/// How a link names its target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// A Markdown link destination, as written (`sub/meeting.md#decisions`).
    Path(String),
    /// A wiki link's note name, as written (`Meeting`, or `sub/Meeting`),
    /// without its `#heading` or `|alias`.
    Wiki(String),
}

/// One link to another note, found in a note's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteLink {
    pub target: LinkTarget,
    /// Byte range of the whole link in the note.
    pub range: Range<usize>,
    /// Zero-based line of the link.
    pub line: u32,
    /// Byte column of the link in its line.
    pub col: u32,
    /// The line around the link, shortened, for the backlinks list.
    pub snippet: String,
}

/// The links in `text` that may point at another note: relative Markdown
/// links and wiki links, outside code. Web links, mail links, pictures and
/// links to a heading of the same note are left out.
///
/// Keeps at most [`MAX_LINKS_PER_NOTE`], also when one line holds more.
pub fn note_links(text: &str) -> Vec<NoteLink> {
    // An opened note drops its byte order mark, so offsets and columns are
    // taken without it too; it would also hide a fence on the first line.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Every link kind (wiki, inline, reference definition) contains `[`.
    if memchr::memchr(b'[', text.as_bytes()).is_none() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut ats = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    let mut line_start = 0usize;
    for (line_ix, line) in text.split_inclusive('\n').enumerate() {
        let start = line_start;
        line_start += line.len();
        let body = line.trim_end_matches(['\n', '\r']);
        if let Some(marker) = fence_marker(body) {
            match fence {
                None => {
                    fence = Some(marker);
                    continue;
                }
                Some((ch, len)) if marker.0 == ch && marker.1 >= len && is_closing(body) => {
                    fence = None;
                    continue;
                }
                Some(_) => {}
            }
        }
        if fence.is_some() || is_indented_code(body) {
            continue;
        }
        let before = out.len();
        links_in_line(body, start, &mut out, MAX_LINKS_PER_NOTE);
        if out.len() > before {
            // The plain line is made once for all of its links, and each
            // snippet only walks a short window of it, so a long line with
            // many links stays linear.
            ats.clear();
            ats.extend(out[before..].iter().map(|link| link.range.start - start));
            let (plain, plain_ats) = plain_line(body, &ats);
            let plain = plain.trim_end();
            for (link, at) in out[before..].iter_mut().zip(plain_ats) {
                link.line = line_ix as u32;
                link.col = (link.range.start - start) as u32;
                link.snippet = snippet(plain, at);
            }
            if out.len() >= MAX_LINKS_PER_NOTE {
                break;
            }
        }
    }
    out
}

/// A fence opener or closer: its character and run length.
fn fence_marker(line: &str) -> Option<(u8, usize)> {
    let bytes = line.as_bytes();
    let mut indent = 0usize;
    while indent < bytes.len() && bytes[indent] == b' ' {
        indent += 1;
        if indent > 3 {
            return None;
        }
    }
    let rest = &bytes[indent..];
    let ch = *rest.first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let len = rest.iter().take_while(|&&b| b == ch).count();
    if len < 3 {
        return None;
    }
    // A backtick fence's info string can't hold a backtick.
    if ch == b'`' && memchr::memchr(b'`', &rest[len..]).is_some() {
        return None;
    }
    Some((ch, len))
}

/// A closing fence has nothing after its run but spaces.
fn is_closing(line: &str) -> bool {
    let trimmed = line.trim();
    let ch = trimmed.as_bytes().first().copied();
    ch.is_some_and(|ch| trimmed.bytes().all(|b| b == ch))
}

/// Four spaces or a tab start an indented code line. List items can also
/// be indented that far, so only lines with no list marker or quote count.
fn is_indented_code(line: &str) -> bool {
    let rest = if let Some(rest) = line.strip_prefix('\t') {
        rest
    } else if let Some(rest) = line.strip_prefix("    ") {
        rest
    } else {
        return false;
    };
    let rest = rest.trim_start();
    !(rest.starts_with(['-', '*', '+', '>'])
        || rest
            .split_once(['.', ')'])
            .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
}

/// Collect the links of one line (no line ending) that starts at byte `base`,
/// until `out` holds `limit` of them.
fn links_in_line(line: &str, base: usize, out: &mut Vec<NoteLink>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    let b = line.as_bytes();
    // Most lines in a workspace contain no `[` at all; skip them in one SIMD scan.
    let Some(first_bracket) = memchr::memchr(b'[', b) else {
        return;
    };
    // A reference definition: `[label]: target`. Only possible if `[` is within
    // the first 4 bytes (at most 3 leading spaces).
    if first_bracket <= 3 {
        if let Some(link) = reference_definition(line, base) {
            out.push(link);
            return;
        }
    }
    let mut budget = ScanBudget::for_line(line);
    let mut i = 0;
    // One long line can hold millions of links, so the limit is checked as
    // they are found, not once the line is done.
    while i < b.len() && out.len() < limit && !budget.is_spent() {
        let Some(rel) = memchr::memchr3(b'[', b'\\', b'`', &b[i..]) else {
            break;
        };
        i += rel;
        match b[i] {
            b'\\' => {
                i += 2;
            }
            b'`' => {
                // Skip a code span: the same run of backticks closes it.
                let run = b[i..].iter().take_while(|&&c| c == b'`').count();
                let after = i + run;
                let close = find_run(&b[after..], run, &mut budget).map(|at| after + at + run);
                i = close.unwrap_or(after);
            }
            b'[' if b.get(i + 1) == Some(&b'[') => {
                if let Some((end, target)) = wiki_link(line, i) {
                    out.push(NoteLink {
                        target: LinkTarget::Wiki(target),
                        range: base + i..base + end,
                        line: 0,
                        col: 0,
                        snippet: String::new(),
                    });
                    i = end;
                } else {
                    i += 1;
                }
            }
            b'[' => {
                let is_image = i > 0 && b[i - 1] == b'!';
                match inline_link(line, i, &mut budget) {
                    Some((end, dest)) => {
                        if !is_image {
                            if let Some(dest) = note_destination(&dest) {
                                out.push(NoteLink {
                                    target: LinkTarget::Path(dest),
                                    range: base + i..base + end,
                                    line: 0,
                                    col: 0,
                                    snippet: String::new(),
                                });
                            }
                        }
                        i = end;
                    }
                    None => i += 1,
                }
            }
            _ => i += 1,
        }
    }
}

/// How many bytes the searches for closing brackets, quotes and backticks may
/// look at on one line. Each opener starts a search, so a long line of openers
/// that never close would take time that grows with the square of its length.
/// Ordinary lines need about their own length. Once it is used up, the rest
/// of the line's links are left out.
struct ScanBudget(usize);

impl ScanBudget {
    fn for_line(line: &str) -> Self {
        Self(line.len().saturating_mul(16).saturating_add(4096))
    }

    fn spend(&mut self, bytes: usize) {
        self.0 = self.0.saturating_sub(bytes);
    }

    fn is_spent(&self) -> bool {
        self.0 == 0
    }
}

/// Offset in `b` of the first run of exactly `run` backticks.
fn find_run(b: &[u8], run: usize, budget: &mut ScanBudget) -> Option<usize> {
    if budget.is_spent() {
        return None;
    }
    let found = find_run_from(b, run);
    budget.spend(found.unwrap_or(b.len()));
    found
}

fn find_run_from(b: &[u8], run: usize) -> Option<usize> {
    let mut i = 0;
    while i < b.len() {
        let rel = memchr::memchr(b'`', &b[i..])?;
        i += rel;
        let len = b[i..].iter().take_while(|&&c| c == b'`').count();
        if len == run {
            return Some(i);
        }
        i += len;
    }
    None
}

/// Characters that end a wiki link's note name, or the link itself.
const WIKI_SPECIAL: [char; 4] = ['#', '|', '[', ']'];

/// `[[Name]]`, `[[Name#Heading]]` or `[[Name|alias]]` at `start`: the end
/// of the link and the note name.
fn wiki_link(line: &str, start: usize) -> Option<(usize, String)> {
    let inner_start = start + 2;
    // The name holds no bracket, so the first one has to be the end.
    let close = memchr::memchr2(b'[', b']', &line.as_bytes()[inner_start..])? + inner_start;
    if !line[close..].starts_with("]]") {
        return None;
    }
    let inner = &line[inner_start..close];
    let name = inner.split('|').next().unwrap_or("");
    let name = name.split('#').next().unwrap_or("").trim();
    if name.is_empty() {
        return None;
    }
    Some((close + 2, name.to_string()))
}

/// `[label](destination "title")` at `start`: the end of the link and its
/// destination. Labels may hold nested brackets (a picture in a link).
fn inline_link(line: &str, start: usize, budget: &mut ScanBudget) -> Option<(usize, String)> {
    let b = line.as_bytes();
    let label_end = label_end(line, start, budget)?;
    if b.get(label_end + 1) != Some(&b'(') {
        return None;
    }
    let mut j = label_end + 2;
    while b.get(j) == Some(&b' ') {
        j += 1;
    }
    let (dest, mut k) = if b.get(j) == Some(&b'<') {
        let found = line[j + 1..].find('>');
        budget.spend(found.unwrap_or(line.len() - j));
        let close = found? + j + 1;
        (line[j + 1..close].to_string(), close + 1)
    } else {
        let mut parens = 0usize;
        let mut k = j;
        while let Some(&c) = b.get(k) {
            match c {
                b'\\' => k += 1,
                b'(' => parens += 1,
                b')' if parens == 0 => break,
                b')' => parens -= 1,
                b' ' | b'\t' => break,
                _ => {}
            }
            k += 1;
        }
        budget.spend(k - j);
        (line[j..k.min(line.len())].to_string(), k)
    };
    // An optional title (`"..."`, `'...'` or `(...)`), then the closing
    // paren. Anything else means this is no link, so a later one on the
    // line isn't swallowed and a `)` inside the title doesn't end it.
    let skip_space = |mut k: usize| {
        while matches!(b.get(k), Some(b' ' | b'\t')) {
            k += 1;
        }
        k
    };
    let had_space = b.get(k).is_some_and(|&c| c == b' ' || c == b'\t');
    k = skip_space(k);
    if b.get(k) != Some(&b')') {
        let closer = match b.get(k) {
            Some(b'"') if had_space => b'"',
            Some(b'\'') if had_space => b'\'',
            Some(b'(') if had_space => b')',
            _ => return None,
        };
        k += 1;
        let title = k;
        while b.get(k).is_some_and(|&c| c != closer) {
            k += if b[k] == b'\\' { 2 } else { 1 };
        }
        budget.spend(k - title);
        if k >= b.len() {
            return None;
        }
        k = skip_space(k + 1);
        if b.get(k) != Some(&b')') {
            return None;
        }
    }
    Some((k + 1, dest))
}

/// The `]` that closes the label opened by the `[` at `start`.
fn label_end(line: &str, start: usize, budget: &mut ScanBudget) -> Option<usize> {
    if budget.is_spent() {
        return None;
    }
    let found = label_end_from(line, start);
    budget.spend(found.unwrap_or(line.len()) - start);
    found
}

fn label_end_from(line: &str, start: usize) -> Option<usize> {
    let b = line.as_bytes();
    let mut depth = 0usize;
    let mut i = start;
    while i < b.len() {
        let rel = memchr::memchr3(b']', b'[', b'\\', &b[i..])?;
        i += rel;
        match b[i] {
            b'\\' => i += 2,
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// `[label]: destination` reference definition, as a link. As in
/// CommonMark, the label ends at the first unescaped `]`, holds no other
/// bracket and isn't blank, a `:` follows it at once, and the rest of the
/// line holds only a valid destination and an optional quoted title.
/// `[[Name]]: …` is a wiki link, not a definition.
fn reference_definition(line: &str, base: usize) -> Option<NoteLink> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let b = line.as_bytes();
    if indent > 3 || b.get(indent) != Some(&b'[') || matches!(b.get(indent + 1), Some(b'^' | b'['))
    {
        return None;
    }
    let mut close = indent + 1;
    loop {
        match b.get(close)? {
            b'\\' => close += 1,
            b'[' => return None,
            b']' => break,
            _ => {}
        }
        close += 1;
    }
    if b.get(close + 1) != Some(&b':') || line[indent + 1..close].trim().is_empty() {
        return None;
    }
    let rest = line[close + 2..].trim_start_matches([' ', '\t']);
    let (dest, after_dest) = if rest.starts_with('<') {
        parse_angle_destination(rest)?
    } else {
        parse_bare_destination(rest)?
    };
    if !is_valid_reference_tail(after_dest) {
        return None;
    }
    let dest = note_destination(dest)?;
    Some(NoteLink {
        target: LinkTarget::Path(dest),
        range: base + indent..base + line.len(),
        line: 0,
        col: 0,
        snippet: String::new(),
    })
}

/// Parse a `<destination>` at the start of `s`, returning `(dest, remainder)`.
/// Requires a closing `>` and rejects unescaped `<` inside.
fn parse_angle_destination(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix('<')?;
    let b = rest.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => {
                if b.get(i + 1).is_some_and(u8::is_ascii_punctuation) {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            b'<' => return None,
            b'>' => return Some((&rest[..i], &rest[i + 1..])),
            _ => i += 1,
        }
    }
    None
}

/// Parse a bare CommonMark link destination at the start of `s`, returning
/// `(dest, remainder)`. Rejects ASCII control characters, unbalanced
/// parentheses, and unescaped `[` or `]`.
fn parse_bare_destination(s: &str) -> Option<(&str, &str)> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut parens = 0usize;
    while i < b.len() {
        match b[i] {
            b' ' | b'\t' => break,
            c if c <= 0x1F || c == 0x7F => return None,
            b'\\' => {
                if b.get(i + 1).is_some_and(u8::is_ascii_punctuation) {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            b'[' | b']' => return None,
            b'(' => {
                parens += 1;
                i += 1;
            }
            b')' => {
                parens = parens.checked_sub(1)?;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if i == 0 || parens != 0 {
        return None;
    }
    Some((&s[..i], &s[i..]))
}

/// Whether the text after a reference definition's destination is either empty
/// (modulo spaces/tabs) or whitespace followed by a single valid CommonMark
/// quoted title (`"..."`, `'...'`, or `(...)`) and optional spaces/tabs.
fn is_valid_reference_tail(after_dest: &str) -> bool {
    if after_dest.is_empty() {
        return true;
    }
    let rest = after_dest.trim_start_matches([' ', '\t']);
    if rest.len() == after_dest.len() {
        return false;
    }
    if rest.is_empty() {
        return true;
    }
    let close = match rest.as_bytes()[0] {
        b'"' => b'"',
        b'\'' => b'\'',
        b'(' => b')',
        _ => return false,
    };
    let b = rest.as_bytes();
    let mut i = 1;
    while i < b.len() {
        match b[i] {
            b'\\' => {
                if b.get(i + 1).is_some_and(u8::is_ascii_punctuation) {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            c if c == close => {
                return rest[i + 1..].trim_matches([' ', '\t']).is_empty();
            }
            b'(' if close == b')' => return false,
            _ => i += 1,
        }
    }
    false
}

/// A destination that may name another note: not empty, not a web or mail
/// link, not only `#heading`.
fn note_destination(dest: &str) -> Option<String> {
    let dest = dest.trim();
    if dest.is_empty() || dest.starts_with('#') || has_url_scheme(dest) || dest.starts_with("//") {
        return None;
    }
    Some(dest.to_string())
}

/// The plain line `line` (see [`plain_line`], trailing spaces trimmed)
/// around its byte `at`, shortened to fit the backlinks list. Walks at most
/// a few hundred characters, however long the line.
fn snippet(line: &str, at: usize) -> String {
    let mut at = at.min(line.len());
    while !line.is_char_boundary(at) {
        at -= 1;
    }
    // The first visible character, unless the link sits in the indent.
    let indent = line.len() - line.trim_start().len();
    let first = if indent <= at { indent } else { 0 };
    // Keep at most `SNIPPET_LEAD_CHARS` characters before the link.
    let mut lead = first;
    let mut cut_before = false;
    let mut count = 0usize;
    for (byte, _) in line[first..at].char_indices().rev() {
        count += 1;
        if count == SNIPPET_LEAD_CHARS {
            lead = first + byte;
        } else if count > SNIPPET_LEAD_CHARS {
            cut_before = true;
            break;
        }
    }
    let mut rest = line[lead..].chars();
    let mut shown = String::with_capacity(SNIPPET_CHARS.min(line.len() - lead) + 6);
    if cut_before {
        shown.push('…');
    }
    for c in rest.by_ref().take(SNIPPET_CHARS) {
        shown.push(if c == '\t' { ' ' } else { c });
    }
    if rest.next().is_some() {
        shown.push('…');
    }
    shown
}

/// The wiki link `[[Name#Heading|alias]]` around byte `at` of `text`: its
/// note name and heading. For Ctrl+click on a wiki link.
pub fn wiki_link_at(text: &str, at: usize) -> Option<(String, Option<String>)> {
    if at > text.len() || !text.is_char_boundary(at) {
        return None;
    }
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = &text[line_start..line_end];
    let at = at - line_start;
    let mut from = 0;
    while let Some(found) = line[from..].find("[[") {
        let start = from + found;
        if start > at {
            break;
        }
        if is_escaped_at(line.as_bytes(), start) {
            from = start + 1;
            continue;
        }
        if let Some((end, name)) = wiki_link(line, start) {
            if at < end {
                let inner = &line[start + 2..end - 2];
                let inner = inner.split('|').next().unwrap_or("");
                let heading = inner
                    .split_once('#')
                    .map(|(_, heading)| heading.trim().to_string())
                    .filter(|heading| !heading.is_empty());
                return Some((name, heading));
            }
            from = end;
        } else {
            from = start + 1;
        }
    }
    None
}

/// `line` with its links shown as their text (`[Meeting](m.md)` reads
/// "Meeting", `[[Meeting|the meeting]]` reads "the meeting"), and where
/// each byte of `ats` (in ascending order) ends up in it. One pass.
fn plain_line(line: &str, ats: &[usize]) -> (String, Vec<usize>) {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut new_ats = Vec::with_capacity(ats.len());
    let mut budget = ScanBudget::for_line(line);
    let mut i = 0;
    while i < line.len() {
        while new_ats.len() < ats.len() && i >= ats[new_ats.len()] {
            new_ats.push(out.len());
        }
        if line[i..].starts_with("[[") {
            if let Some((end, _)) = wiki_link(line, i) {
                let inner = &line[i + 2..end - 2];
                let shown = match inner.split_once('|') {
                    Some((_, alias)) => alias.trim(),
                    None => inner.trim(),
                };
                out.push_str(shown);
                i = end;
                continue;
            }
        }
        if b[i] == b'[' && (i == 0 || b[i - 1] != b'!') {
            if let (Some(close), Some((end, _))) = (
                label_end(line, i, &mut budget),
                inline_link(line, i, &mut budget),
            ) {
                out.push_str(&line[i + 1..close]);
                i = end;
                continue;
            }
        }
        let Some(ch) = line[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    new_ats.resize(ats.len(), out.len());
    (out, new_ats)
}

#[cfg(unix)]
fn is_already_normalized(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let b = path.as_os_str().as_bytes();
    if b.is_empty() {
        return false;
    }
    if b == b"/" {
        return true;
    }
    if b.last() == Some(&b'/') {
        return false;
    }
    let mut start = 0usize;
    while start <= b.len() {
        let end = memchr::memchr(b'/', &b[start..]).map_or(b.len(), |i| start + i);
        let seg = &b[start..end];
        if (seg.is_empty() && start > 0) || seg == b"." || seg == b".." {
            return false;
        }
        if end == b.len() {
            break;
        }
        start = end + 1;
    }
    true
}

#[cfg(not(unix))]
fn is_already_normalized(_path: &Path) -> bool {
    false
}

/// `path` with `.` and `..` folded away, without touching the disk.
pub fn normalize_path(path: &Path) -> PathBuf {
    if is_already_normalized(path) {
        return path.to_path_buf();
    }
    let mut out = PathBuf::with_capacity(path.as_os_str().len());
    normalize_path_into(path, &mut out);
    out
}

fn normalize_path_into(path: &Path, out: &mut PathBuf) {
    out.clear();
    if is_already_normalized(path) {
        out.push(path);
        return;
    }
    for part in path.components() {
        match part {
            Component::CurDir => {}
            // Only a named folder cancels a `..`: a leading `..` stays
            // (`../../a.md`), and `..` at the root stays at the root.
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                None | Some(Component::ParentDir | Component::CurDir) => out.push(".."),
            },
            // `PathBuf::push` would read a name like `a:b.md` as a Windows
            // drive and drop everything before it, so a name is appended
            // after a separator by hand.
            Component::Normal(name) => {
                let ends_with_separator = out
                    .as_os_str()
                    .as_encoded_bytes()
                    .last()
                    .is_some_and(|&b| b == b'/' || b == b'\\');
                if !out.as_os_str().is_empty() && !ends_with_separator {
                    out.as_mut_os_string().push(std::path::MAIN_SEPARATOR_STR);
                }
                out.as_mut_os_string().push(name);
            }
            other => out.push(other.as_os_str()),
        }
    }
}

/// Case-folded form of a path or name, borrowing when already lowercase ASCII
/// with `/` separators so lookups avoid allocating.
fn fold_cow(text: &str) -> Cow<'_, str> {
    if text
        .bytes()
        .all(|b| b < 0x80 && b != b'\\' && !b.is_ascii_uppercase())
    {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    if text.is_ascii() {
        for b in text.bytes() {
            out.push(if b == b'\\' {
                '/'
            } else {
                b.to_ascii_lowercase() as char
            });
        }
    } else {
        for ch in text.chars() {
            if ch == '\\' {
                out.push('/');
            } else {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
            }
        }
    }
    Cow::Owned(out)
}

#[inline]
fn ends_with_folder(dir: &str, folder: &str) -> bool {
    dir == folder
        || (dir.len() > folder.len()
            && dir.ends_with(folder)
            && dir.as_bytes()[dir.len() - folder.len() - 1] == b'/')
}

/// Strip `.md` or `.markdown` case-insensitively without allocating.
fn strip_md_extension(name: &str) -> Option<&str> {
    let bytes = name.as_bytes();
    if bytes.len() >= 3 && bytes[bytes.len() - 3..].eq_ignore_ascii_case(b".md") {
        Some(&name[..bytes.len() - 3])
    } else if bytes.len() >= 9 && bytes[bytes.len() - 9..].eq_ignore_ascii_case(b".markdown") {
        Some(&name[..bytes.len() - 9])
    } else {
        None
    }
}

/// A note name without its Markdown extension, case-folded.
fn folded_stem(path: &Path) -> Option<Box<str>> {
    let name = path.file_name()?.to_str()?;
    let stem = strip_md_extension(name)?;
    Some(Box::from(fold_cow(stem).as_ref()))
}

/// Inline single-path storage for [`NoteNames`], avoiding a `Vec` allocation
/// for the >99% of paths and stems that are unique.
#[derive(Debug, Clone)]
enum PathSlot {
    One(Arc<Path>),
    Many(Vec<Arc<Path>>),
}

impl PathSlot {
    fn push(&mut self, path: Arc<Path>) {
        match self {
            PathSlot::One(first) => {
                let prev = Arc::clone(first);
                *self = PathSlot::Many(vec![prev, path]);
            }
            PathSlot::Many(list) => list.push(path),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[Arc<Path>] {
        match self {
            PathSlot::One(one) => std::slice::from_ref(one),
            PathSlot::Many(list) => list.as_slice(),
        }
    }
}

/// The workspace's notes, by path and by name, for resolving link targets.
#[derive(Debug, Default, Clone)]
pub struct NoteNames {
    /// Case-insensitive lookup is a fallback. Different files can share a key.
    by_path: FxHashMap<Box<str>, PathSlot>,
    /// Notes keyed by case-folded name without extension. Several notes
    /// can share a name in different folders.
    by_name: FxHashMap<Box<str>, PathSlot>,
    /// True if any two notes share a case-folded full path (e.g. `Plan.md` and `plan.md`).
    has_case_collisions: bool,
}

impl NoteNames {
    pub fn new<'a>(notes: impl IntoIterator<Item = &'a Path>) -> Self {
        let iter = notes.into_iter();
        let cap = iter.size_hint().0;
        let mut names = Self {
            by_path: FxHashMap::with_capacity_and_hasher(cap, Default::default()),
            by_name: FxHashMap::with_capacity_and_hasher(cap, Default::default()),
            has_case_collisions: false,
        };
        let mut norm_buf = PathBuf::new();
        for path in iter {
            let shared: Arc<Path> = if is_already_normalized(path) {
                Arc::from(path)
            } else {
                normalize_path_into(path, &mut norm_buf);
                Arc::from(norm_buf.as_path())
            };
            if let Some(stem) = folded_stem(&shared) {
                names
                    .by_name
                    .entry(stem)
                    .and_modify(|slot| slot.push(Arc::clone(&shared)))
                    .or_insert_with(|| PathSlot::One(Arc::clone(&shared)));
            }
            let folded_path: Box<str> = Box::from(fold_cow(&shared.to_string_lossy()).as_ref());
            match names.by_path.entry(folded_path) {
                std::collections::hash_map::Entry::Occupied(mut occ) => {
                    occ.get_mut().push(shared);
                    names.has_case_collisions = true;
                }
                std::collections::hash_map::Entry::Vacant(vac) => {
                    vac.insert(PathSlot::One(shared));
                }
            }
        }
        names
    }

    /// The note `target`, written in the note at `source`, points at, as
    /// the workspace spells its path. `None` when it is not a workspace note.
    pub fn resolve(&self, source: &Path, target: &LinkTarget) -> Option<&Path> {
        self.resolve_arc(source, target).map(Arc::as_ref)
    }

    fn resolve_arc(&self, source: &Path, target: &LinkTarget) -> Option<&Arc<Path>> {
        let mut scratch = PathBuf::new();
        let mut norm_scratch = PathBuf::new();
        self.resolve_arc_with_scratch(
            source,
            source.parent(),
            target,
            &mut scratch,
            &mut norm_scratch,
        )
    }

    fn resolve_arc_with_scratch(
        &self,
        source: &Path,
        source_parent: Option<&Path>,
        target: &LinkTarget,
        join_buf: &mut PathBuf,
        norm_buf: &mut PathBuf,
    ) -> Option<&Arc<Path>> {
        match target {
            LinkTarget::Path(dest) => {
                let path_part = dest.split('#').next().unwrap_or("");
                if path_part.is_empty() {
                    return None;
                }
                let dir = source_parent?;
                let has_pct = memchr::memchr(b'%', path_part.as_bytes()).is_some();
                let decoded: Cow<'_, str> = if has_pct {
                    Cow::Owned(percent_decode(path_part))
                } else {
                    Cow::Borrowed(path_part)
                };
                self.lookup_joined(dir, &decoded, join_buf, norm_buf)
                    .or_else(|| {
                        // A name that really contains `%20`.
                        (has_pct && decoded.as_ref() != path_part)
                            .then(|| self.lookup_joined(dir, path_part, join_buf, norm_buf))
                            .flatten()
                    })
            }
            LinkTarget::Wiki(name) => self.resolve_wiki_arc(source, source_parent, name),
        }
    }

    fn lookup_joined(
        &self,
        dir: &Path,
        rel: &str,
        join_buf: &mut PathBuf,
        norm_buf: &mut PathBuf,
    ) -> Option<&Arc<Path>> {
        join_buf.clear();
        if Path::new(rel).is_absolute() {
            join_buf.push(rel);
        } else {
            // Fast path: peel leading `../` against `dir` directly to avoid
            // copying segments only to pop them during normalization.
            #[cfg(unix)]
            {
                let mut cur_dir = dir;
                let mut tail = rel;
                while let Some(rest) = tail.strip_prefix("../") {
                    if let Some(parent) = cur_dir.parent() {
                        cur_dir = parent;
                        // `..//x` is `../x`: a leftover `/` would make the
                        // tail absolute and `push` would drop `cur_dir`.
                        tail = rest.trim_start_matches('/');
                    } else {
                        break;
                    }
                }
                join_buf.push(cur_dir);
                if !tail.is_empty() {
                    join_buf.push(tail);
                }
            }
            #[cfg(not(unix))]
            {
                join_buf.push(dir);
                join_buf.push(rel);
            }
        }
        if is_already_normalized(join_buf) {
            self.lookup_arc(join_buf)
        } else {
            normalize_path_into(join_buf, norm_buf);
            self.lookup_arc(norm_buf)
        }
    }

    fn lookup_arc(&self, path: &Path) -> Option<&Arc<Path>> {
        let s = path.to_string_lossy();
        let folded = fold_cow(&s);
        let slot = self.by_path.get(folded.as_ref())?;
        match slot {
            PathSlot::One(only) => Some(only),
            PathSlot::Many(list) => list.iter().find(|p| p.as_ref() == path),
        }
    }

    /// `[[Name]]` or `[[folder/Name]]`: the note of that name, preferring
    /// one in the linking note's own folder, then the nearest by path.
    fn resolve_wiki_arc(
        &self,
        source: &Path,
        source_parent: Option<&Path>,
        name: &str,
    ) -> Option<&Arc<Path>> {
        // Never a name `wiki_link` would read back: it splits there.
        if name.contains(WIKI_SPECIAL) {
            return None;
        }
        let name = name.trim();
        let folded = fold_cow(name);
        // `[[plan.md]]` names that file even beside a `plan.markdown`.
        let (folded_no_ext, ext) = match folded.strip_suffix(".md") {
            Some(stem) => (stem, Some("md")),
            None => match folded.strip_suffix(".markdown") {
                Some(stem) => (stem, Some("markdown")),
                None => (folded.as_ref(), None),
            },
        };
        let (folder, stem) = match folded_no_ext.rsplit_once('/') {
            Some((folder, stem)) => (Some(folder), stem),
            None => (None, folded_no_ext),
        };
        let slot = self.by_name.get(stem)?;
        let best: &Arc<Path> = match slot {
            PathSlot::One(only) => {
                // Fast path: unique note name (>99% of wiki links).
                if let Some(folder) = folder {
                    let dir = only.parent()?;
                    let dir_s = dir.to_string_lossy();
                    let dir_f = fold_cow(&dir_s);
                    if !ends_with_folder(&dir_f, folder) {
                        return None;
                    }
                }
                if let Some(ext) = ext {
                    if !only
                        .extension()
                        .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case(ext))
                    {
                        return None;
                    }
                }
                // Preserve original behavior: if `source` has no parent, return None.
                source_parent?;
                if !self.has_case_collisions {
                    return Some(only);
                }
                only
            }
            PathSlot::Many(candidates) => {
                let source_dir_s = source_parent?.to_string_lossy();
                let source_dir_f = fold_cow(&source_dir_s);
                let source_dir = Path::new(source_dir_f.as_ref());
                let source_depth = source_dir.components().count();
                candidates
                    .iter()
                    .filter(|path| match folder {
                        Some(folder) => path.parent().is_some_and(|dir| {
                            let dir_s = dir.to_string_lossy();
                            let dir_f = fold_cow(&dir_s);
                            ends_with_folder(&dir_f, folder)
                        }),
                        None => true,
                    })
                    .filter(|path| {
                        ext.is_none_or(|ext| {
                            path.extension()
                                .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case(ext))
                        })
                    })
                    .min_by_key(|path| {
                        // Count the steps up to the common ancestor and back down.
                        // Prefer shallower paths, then alphabetical order, on ties.
                        let key = fold_cow(&path.to_string_lossy()).into_owned();
                        let dir = Path::new(&key).parent().unwrap_or(Path::new(""));
                        let depth = dir.components().count();
                        let shared = source_dir
                            .components()
                            .zip(dir.components())
                            .take_while(|(a, b)| a == b)
                            .count();
                        (source_depth + depth - 2 * shared, depth, key)
                    })?
            }
        };
        if !self.has_case_collisions {
            return Some(best);
        }
        // A folded path can name multiple real files. Accept a unique exact
        // spelling, including any folder the author specified, or let the
        // picker fall back to a Markdown path.
        let _ = source;
        let best_s = best.to_string_lossy();
        let best_f = fold_cow(&best_s);
        let variants = self.by_path.get(best_f.as_ref())?.as_slice();
        if variants.len() == 1 {
            return Some(best);
        }
        let mut exact = variants
            .iter()
            .filter(|path| path.ends_with(name) || path.with_extension("").ends_with(name));
        let found = exact.next()?;
        exact.next().is_none().then_some(found)
    }
}

/// Shared empty link list for notes with no outgoing links.
fn empty_links() -> Arc<Vec<NoteLink>> {
    static EMPTY: OnceLock<Arc<Vec<NoteLink>>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::new(Vec::new())))
}

/// A note that links to the note being shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backlink {
    pub source: PathBuf,
    /// Zero-based line of the link in `source`.
    pub line: u32,
    /// Byte column of the link in that line.
    pub col: u32,
    pub snippet: String,
}

/// When a note was last read, to skip notes that haven't changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub modified: Option<SystemTime>,
    pub len: u64,
}

impl FileStamp {
    pub fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Self {
            modified: meta.modified().ok(),
            len: meta.len(),
        })
    }
}

/// The links of one note.
#[derive(Debug, Clone)]
pub struct SourceLinks {
    /// `None` for text that isn't saved yet (an edited tab).
    pub stamp: Option<FileStamp>,
    pub links: Arc<Vec<NoteLink>>,
}

/// Which notes link to which, for the backlinks list.
#[derive(Debug, Default, Clone)]
pub struct LinkIndex {
    /// Every indexed note's own links, by its path.
    pub sources: HashMap<PathBuf, SourceLinks>,
    /// Backlinks by the exact workspace path of the resolved note.
    by_target: FxHashMap<Arc<Path>, Vec<Backlink>>,
    /// The workspace notes the links were resolved against (shared with `LinkState`).
    names: Arc<NoteNames>,
}

impl LinkIndex {
    /// Build the backlinks from `sources` (each note's own links), with
    /// targets resolved against the workspace's notes.
    #[cfg(test)]
    pub fn from_sources(sources: HashMap<PathBuf, SourceLinks>, names: NoteNames) -> Self {
        Self::from_sources_shared(sources, Arc::new(names))
    }

    /// Build the backlinks using a shared [`NoteNames`] table.
    pub fn from_sources_shared(
        sources: HashMap<PathBuf, SourceLinks>,
        names: Arc<NoteNames>,
    ) -> Self {
        let mut index = Self {
            sources,
            by_target: FxHashMap::default(),
            names,
        };
        index.relink();
        index
    }

    /// Recompute every backlink from the stored links.
    pub fn relink(&mut self) {
        let names = &self.names;
        let mut by_target: FxHashMap<Arc<Path>, Vec<Backlink>> = FxHashMap::default();
        // Visit only notes that actually contain links, in a fixed order so
        // the list doesn't reshuffle between builds.
        let mut sources: Vec<(&PathBuf, &SourceLinks)> = self
            .sources
            .iter()
            .filter(|(_, entry)| !entry.links.is_empty())
            .collect();
        sources.sort_by(|a, b| a.0.cmp(b.0));
        let mut join_buf = PathBuf::new();
        let mut norm_buf = PathBuf::new();
        for (source, entry) in sources {
            add_backlinks(
                &mut by_target,
                source,
                &entry.links,
                names,
                &mut join_buf,
                &mut norm_buf,
            );
        }
        self.by_target = by_target;
    }

    /// Notes that link to `target`, ordered by note path then line.
    pub fn backlinks(&self, target: &Path) -> &[Backlink] {
        // Fast path: exact workspace path (zero allocations).
        if let Some(list) = self.by_target.get(target) {
            return list.as_slice();
        }
        // If `target` is an exact known source path with no entry in `by_target`,
        // it has zero backlinks; avoid normalizing and case-folding on every frame.
        if self.sources.contains_key(target) {
            return &[];
        }
        let norm: Cow<'_, Path> = if is_already_normalized(target) {
            Cow::Borrowed(target)
        } else {
            Cow::Owned(normalize_path(target))
        };
        self.names
            .lookup_arc(&norm)
            .and_then(|path| self.by_target.get(path.as_ref()))
            .map_or(&[], Vec::as_slice)
    }
}

fn add_backlinks(
    by_target: &mut FxHashMap<Arc<Path>, Vec<Backlink>>,
    source: &Path,
    links: &[NoteLink],
    names: &NoteNames,
    join_buf: &mut PathBuf,
    norm_buf: &mut PathBuf,
) {
    let source_parent = source.parent();
    for link in links {
        let Some(target) =
            names.resolve_arc_with_scratch(source, source_parent, &link.target, join_buf, norm_buf)
        else {
            continue;
        };
        // A note's links to itself aren't backlinks.
        if target.as_ref() == source {
            continue;
        }
        let list = match by_target.get_mut(target.as_ref()) {
            Some(list) => list,
            None => by_target
                .entry(Arc::clone(target))
                .or_insert_with(|| Vec::with_capacity(1)),
        };
        // One line that links to the same note more than once is listed
        // once, even with other links between. A source's links are added
        // together, so its earlier row for the line is the last one.
        if list
            .last()
            .is_some_and(|b| b.source == source && b.line == link.line)
        {
            continue;
        }
        if list.len() >= MAX_BACKLINKS {
            continue;
        }
        list.push(Backlink {
            source: source.to_path_buf(),
            line: link.line,
            col: link.col,
            snippet: link.snippet.clone(),
        });
    }
}

/// Threads that read notes while the index is built.
const INDEX_THREADS: usize = 4;

/// Build the index for `notes`, reading only the notes that changed since
/// `previous` was built (or are listed in `force`). `read` returns a note's
/// text, or `None` for one that is too big or unreadable. Runs on a
/// background thread; the reads are spread over a few threads.
#[cfg(test)]
pub fn build_link_index<T: AsRef<str>>(
    notes: &[PathBuf],
    previous: &HashMap<PathBuf, SourceLinks>,
    force: &HashSet<PathBuf>,
    read: impl Fn(&Path) -> Option<T> + Sync,
) -> LinkIndex {
    let names = Arc::new(NoteNames::new(notes.iter().map(PathBuf::as_path)));
    let (sources, _) = scan_sources(notes, previous, force, &read);
    LinkIndex::from_sources_shared(sources, names)
}

/// Incremental app-facing build that reuses a pre-built shared [`NoteNames`]
/// and, when the note set and every note's links are unchanged, returns
/// `previous` itself (no relink, no copy of its maps).
pub fn build_link_index_with_names<T: AsRef<str>>(
    notes: &[PathBuf],
    previous: &Arc<LinkIndex>,
    names: Arc<NoteNames>,
    force: &HashSet<PathBuf>,
    read: impl Fn(&Path) -> Option<T> + Sync,
) -> Arc<LinkIndex> {
    let (sources, any_reread) = scan_sources(notes, &previous.sources, force, &read);
    if !any_reread
        && Arc::ptr_eq(&previous.names, &names)
        && sources.len() == previous.sources.len()
    {
        return Arc::clone(previous);
    }
    Arc::new(LinkIndex::from_sources_shared(sources, names))
}

fn scan_sources<T: AsRef<str>>(
    notes: &[PathBuf],
    previous: &HashMap<PathBuf, SourceLinks>,
    force: &HashSet<PathBuf>,
    read: &(impl Fn(&Path) -> Option<T> + Sync),
) -> (HashMap<PathBuf, SourceLinks>, bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let any_changed = AtomicBool::new(false);
    let index_one = |path: &PathBuf| -> (PathBuf, SourceLinks) {
        let key_cow: Cow<'_, Path> = if is_already_normalized(path) {
            Cow::Borrowed(path.as_path())
        } else {
            Cow::Owned(normalize_path(path))
        };
        let stamp = FileStamp::of(path);
        if let Some(old) = previous.get(key_cow.as_ref()) {
            if stamp.is_some() && old.stamp == stamp && !force.contains(key_cow.as_ref()) {
                return (key_cow.into_owned(), old.clone());
            }
        }
        any_changed.store(true, Ordering::Relaxed);
        let links = read(path)
            .map(|text| note_links(text.as_ref()))
            .unwrap_or_default();
        let links = if links.is_empty() {
            empty_links()
        } else {
            Arc::new(links)
        };
        (key_cow.into_owned(), SourceLinks { stamp, links })
    };
    let threads = INDEX_THREADS.min(notes.len().max(1));
    let chunk = notes.len().div_ceil(threads).max(1);
    let index_one = &index_one;
    let mut sources = HashMap::with_capacity(notes.len());
    std::thread::scope(|scope| {
        let handles: Vec<_> = notes
            .chunks(chunk)
            .map(|part| scope.spawn(move || part.iter().map(index_one).collect::<Vec<_>>()))
            .collect();
        for handle in handles {
            for (k, v) in handle.join().unwrap_or_default() {
                sources.insert(k, v);
            }
        }
    });
    (sources, any_changed.load(Ordering::Relaxed))
}

/// Whether a workspace file is a note whose links are indexed.
pub fn is_indexed_note(file_type: FileType) -> bool {
    file_type == FileType::Markdown
}

/// The Markdown link text the `[[` picker writes for `target`, from a note
/// stored at `source` (or the workspace folder for an untitled note).
pub fn markdown_link_to(source_dir: &Path, target: &Path) -> String {
    let title = target
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!(
        "[{}]({})",
        escape_label(&title),
        markdown_destination_to(source_dir, target)
    )
}

/// The encoded link destination for `target` from a note in `source_dir`.
fn markdown_destination_to(source_dir: &Path, target: &Path) -> String {
    let mut dest = relative_path(source_dir, target);
    // `Notes: Q4.md` would read as a `Notes:` URL (or `a:b.md` as a drive
    // path), which isn't indexed and won't open: `./` keeps it a file.
    if !Path::new(&dest).is_absolute() && dest.split('/').next().is_some_and(|s| s.contains(':')) {
        dest.insert_str(0, "./");
    }
    encode_destination(&dest)
}

/// The edits that keep the relative Markdown links in `text`, written for a
/// note at `old_source`, pointing at the same notes once the note is saved
/// at `new_source`: an untitled note's links are written from the
/// workspace folder, and saving it into a subfolder would break them.
/// Links that already resolve the same from both places, that point at no
/// known note, or whose destination can't be found exactly are left as
/// they are. Edits come in text order and don't overlap.
pub fn relink_edits(
    text: &str,
    old_source: &Path,
    new_source: &Path,
    names: &NoteNames,
) -> Vec<(Range<usize>, String)> {
    let Some(new_dir) = new_source.parent() else {
        return Vec::new();
    };
    if old_source.parent() == Some(new_dir) {
        return Vec::new();
    }
    let mut edits = Vec::new();
    for link in note_links(text) {
        let LinkTarget::Path(dest) = &link.target else {
            continue;
        };
        let Some(target) = names.resolve(old_source, &link.target) else {
            continue;
        };
        if names.resolve(new_source, &link.target) == Some(target) {
            continue;
        }
        let Some(written) = text.get(link.range.clone()) else {
            continue;
        };
        // The destination is the first copy of it after the label (a title
        // after it may repeat it), between `(`, `<` or a space and `)`,
        // `>` or a space.
        let Some(label) = label_end_from(written, 0) else {
            continue;
        };
        let Some(at) = written[label + 1..]
            .match_indices(dest.as_str())
            .map(|(i, _)| label + 1 + i)
            .find(|&at| {
                let before = written[..at].chars().next_back();
                let after = written[at + dest.len()..].chars().next();
                matches!(before, Some('(' | '<' | ' ' | '\t'))
                    && matches!(after, None | Some(')' | '>' | ' ' | '\t'))
            })
        else {
            continue;
        };
        let fragment = dest.find('#').map_or("", |i| &dest[i..]);
        let start = link.range.start + at;
        edits.push((
            start..start + dest.len(),
            format!("{}{fragment}", markdown_destination_to(new_dir, target)),
        ));
    }
    edits
}

/// The wiki link text the `[[` picker writes for `target` in the note at
/// `source`: `[[Name]]`, or `[[folder/Name]]` when another note of the same
/// name would win. `None` when no wiki link would point at `target` (a
/// note at the top of the workspace sharing its name with a closer one, or
/// a name holding `#`, `|` or a bracket); the picker writes a Markdown
/// link then.
pub fn wiki_link_to(
    source: &Path,
    target: &Path,
    root: &Path,
    names: &NoteNames,
) -> Option<String> {
    let stem = target
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let target_key = normalize_path(target);
    // `#`, `|` and brackets mean something inside `[[…]]`, so a name that
    // holds one can't be written as a wiki link.
    let resolves = |name: &str| {
        !name.contains(WIKI_SPECIAL)
            && names
                .resolve(source, &LinkTarget::Wiki(name.to_string()))
                .is_some_and(|found| found == target_key)
    };
    if resolves(&stem) {
        return Some(format!("[[{stem}]]"));
    }
    let rel = relative_path(root, target);
    let rel = rel
        .strip_suffix(".md")
        .or_else(|| rel.strip_suffix(".markdown"))
        .unwrap_or(&rel);
    resolves(rel).then(|| format!("[[{rel}]]"))
}

/// `target` relative to the folder `from`, with `/` separators.
pub fn relative_path(from: &Path, target: &Path) -> String {
    let from = normalize_path(from);
    let target = normalize_path(target);
    let from_parts: Vec<_> = from.components().collect();
    let target_parts: Vec<_> = target.components().collect();
    let common = from_parts
        .iter()
        .zip(&target_parts)
        .take_while(|(a, b)| a == b)
        .count();
    // Different drives or roots: keep the full path.
    if common == 0 && (from.has_root() || target.has_root()) {
        return target.to_string_lossy().replace('\\', "/");
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..from_parts.len() {
        parts.push("..".into());
    }
    for part in &target_parts[common..] {
        parts.push(part.as_os_str().to_string_lossy().into_owned());
    }
    parts.join("/")
}

/// A link destination with the characters that would end it, or change
/// what it names, percent-encoded. [`NoteNames::resolve`] and the click
/// handler split off `#heading` first, then decode.
fn encode_destination(dest: &str) -> String {
    let mut out = String::with_capacity(dest.len());
    for c in dest.chars() {
        match c {
            // `%` first, so a name that really holds `%20` reads back as
            // written; `#` would start the heading part.
            '%' => out.push_str("%25"),
            '#' => out.push_str("%23"),
            ' ' => out.push_str("%20"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            _ => out.push(c),
        }
    }
    out
}

/// A link label with the brackets that would end it escaped.
fn escape_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    for c in label.chars() {
        if matches!(c, '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(text: &str) -> Vec<LinkTarget> {
        note_links(text)
            .into_iter()
            .map(|link| link.target)
            .collect()
    }

    fn path(s: &str) -> LinkTarget {
        LinkTarget::Path(s.to_string())
    }

    fn wiki(s: &str) -> LinkTarget {
        LinkTarget::Wiki(s.to_string())
    }

    #[test]
    fn reads_markdown_and_wiki_links() {
        let text = "See [plan](plan.md), [[Ideas]], [[Ideas#Later]] and [[Ideas|my ideas]].\n";
        assert_eq!(
            targets(text),
            vec![path("plan.md"), wiki("Ideas"), wiki("Ideas"), wiki("Ideas")]
        );
    }

    #[test]
    fn reads_relative_encoded_and_anchored_paths() {
        let text =
            "[a](../up/a.md) [b](My%20Note.md#part) [c](<with space.md>) [d](sub/d.md \"title\")";
        assert_eq!(
            targets(text),
            vec![
                path("../up/a.md"),
                path("My%20Note.md#part"),
                path("with space.md"),
                path("sub/d.md"),
            ]
        );
    }

    #[test]
    fn reads_reference_definitions_but_not_footnotes() {
        let text = "[m]: meeting.md\n[^1]: a footnote\n";
        assert_eq!(targets(text), vec![path("meeting.md")]);
    }

    #[test]
    fn skips_web_links_headings_images_and_code() {
        let text = "[web](https://x.org) [mail](mailto:a@b.c) [h](#top) ![pic](p.png)\n\
                    `[[Inline]]` and ``[x](x.md)``\n\
                    ```\n[[Fenced]]\n```\n\
                    ~~~~\n[f](f.md)\n~~~~\n\
                    \x20   [[Indented]]\n\
                    - [real](real.md)\n";
        assert_eq!(targets(text), vec![path("real.md")]);
    }

    #[test]
    fn escaped_brackets_are_not_links() {
        assert!(targets("\\[[Not]] \\[x](x.md)").is_empty());
    }

    #[test]
    fn records_line_column_and_a_plain_snippet() {
        let text = "intro\n  Read [the plan](plan.md) first, then [[Ideas|ideas]].\n";
        let links = note_links(text);
        assert_eq!(links.len(), 2);
        assert_eq!((links[0].line, links[0].col), (1, 7));
        assert_eq!(links[0].snippet, "Read the plan first, then ideas.");
        assert_eq!(&text[links[1].range.clone()], "[[Ideas|ideas]]");
    }

    #[test]
    fn long_lines_are_cut_around_the_link() {
        let line = format!("{} [[Far]] {}", "word ".repeat(40), "tail ".repeat(40));
        let links = note_links(&line);
        let snippet = &links[0].snippet;
        assert!(
            snippet.starts_with('…') && snippet.ends_with('…'),
            "{snippet}"
        );
        assert!(snippet.contains("Far"));
        assert!(snippet.chars().count() <= SNIPPET_CHARS + 2);
    }

    fn names(paths: &[&str]) -> NoteNames {
        let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        NoteNames::new(paths.iter().map(PathBuf::as_path))
    }

    #[test]
    fn relinking_keeps_links_pointing_at_the_same_notes_from_the_new_place() {
        let names = names(&["/w/a.md", "/w/sub/My Note.md", "/w/up/b.md"]);
        let text = "[a](a.md) and [n](sub/My%20Note.md#x) and [up/b.md](<up/b.md> \"up/b.md\")\n\
                    [gone](nowhere.md) [web](https://x.y/a.md)\n\
                    ```\n[a](a.md)\n```\n[ref]: up/b.md\n";
        let edits = relink_edits(
            text,
            Path::new("/w/untitled.md"),
            Path::new("/w/sub/new.md"),
            &names,
        );
        let mut out = text.to_string();
        for (range, new) in edits.iter().rev() {
            out.replace_range(range.clone(), new);
        }
        assert_eq!(
            out,
            "[a](../a.md) and [n](My%20Note.md#x) and [up/b.md](<../up/b.md> \"up/b.md\")\n\
             [gone](nowhere.md) [web](https://x.y/a.md)\n\
             ```\n[a](a.md)\n```\n[ref]: ../up/b.md\n"
        );
        // Every link still names the note it named before.
        for (old, new) in note_links(text).iter().zip(note_links(&out).iter()) {
            assert_eq!(
                names.resolve(Path::new("/w/untitled.md"), &old.target),
                names.resolve(Path::new("/w/sub/new.md"), &new.target),
            );
        }
        // Saving into the same folder changes nothing.
        assert!(relink_edits(
            text,
            Path::new("/w/untitled.md"),
            Path::new("/w/n.md"),
            &names
        )
        .is_empty());
    }

    #[test]
    fn resolves_paths_against_the_linking_note() {
        let names = names(&["/w/a.md", "/w/sub/My Note.md", "/w/up/b.md"]);
        let source = Path::new("/w/sub/s.md");
        assert_eq!(
            names.resolve(source, &path("My%20Note.md#x")),
            Some(Path::new("/w/sub/My Note.md"))
        );
        assert_eq!(
            names.resolve(source, &path("../a.md")),
            Some(Path::new("/w/a.md"))
        );
        assert_eq!(
            names.resolve(source, &path("./../up/B.MD")),
            Some(Path::new("/w/up/b.md"))
        );
        assert_eq!(names.resolve(source, &path("missing.md")), None);
    }

    #[test]
    fn wiki_names_prefer_the_same_folder() {
        let names = names(&["/w/Plan.md", "/w/work/plan.md", "/w/work/deep/x/plan.md"]);
        assert_eq!(
            names.resolve(Path::new("/w/work/s.md"), &wiki("plan")),
            Some(Path::new("/w/work/plan.md"))
        );
        assert_eq!(
            names.resolve(Path::new("/w/other/s.md"), &wiki("Plan")),
            Some(Path::new("/w/Plan.md"))
        );
        assert_eq!(
            names.resolve(Path::new("/w/s.md"), &wiki("x/plan")),
            Some(Path::new("/w/work/deep/x/plan.md"))
        );
    }

    #[test]
    fn wiki_names_prefer_the_shortest_walk_from_the_source_folder() {
        let source = Path::new("/notes/client/work/home.md");
        let notes = names(&[
            "/notes/Plan.md",
            "/notes/client/Plan.md",
            "/notes/other/Plan.md",
            "/notes/Ideas.md",
            "/notes/client/work/drafts/Ideas.md",
        ]);
        assert_eq!(
            notes.resolve(source, &wiki("Plan")),
            Some(Path::new("/notes/client/Plan.md"))
        );
        assert_eq!(
            notes.resolve(source, &wiki("Ideas")),
            Some(Path::new("/notes/client/work/drafts/Ideas.md"))
        );
        assert_eq!(
            notes.resolve(source, &wiki("other/Plan")),
            Some(Path::new("/notes/other/Plan.md"))
        );
    }

    fn entry(text: &str) -> SourceLinks {
        SourceLinks {
            stamp: None,
            links: Arc::new(note_links(text)),
        }
    }

    #[test]
    fn case_distinct_notes_keep_their_own_links_and_backlinks() {
        let root = Path::new("/notes");
        let source = root.join("home.md");
        let upper = root.join("Plan.md");
        let lower = root.join("plan.md");
        for targets in [[&upper, &lower], [&lower, &upper]] {
            let names = NoteNames::new(targets.map(PathBuf::as_path));
            for target in targets {
                let text = wiki_link_to(&source, target, root, &names)
                    .unwrap_or_else(|| markdown_link_to(root, target));
                assert_eq!(
                    names.resolve(&source, &note_links(&text)[0].target),
                    Some(target.as_path()),
                    "{text}"
                );
            }
            assert_eq!(names.resolve(&source, &wiki("PLAN")), None);
            let sources = HashMap::from([
                (source.clone(), entry("[p](plan.md)")),
                (lower.clone(), entry("[[Plan]]")),
            ]);
            let index = LinkIndex::from_sources(sources, names);
            assert_eq!(index.backlinks(&upper).len(), 1);
            assert_eq!(index.backlinks(&upper)[0].source, lower);
            assert_eq!(index.backlinks(&lower).len(), 1);
            assert_eq!(index.backlinks(&lower)[0].source, source);
        }
    }

    #[test]
    fn ambiguous_stem_needs_an_explicit_extension() {
        let root = Path::new("/notes");
        let source = root.join("home.md");
        let names = names(&["/notes/plan.md", "/notes/plan.MD"]);
        assert_eq!(names.resolve(&source, &wiki("plan")), None);
        for target in [root.join("plan.md"), root.join("plan.MD")] {
            let text = wiki_link_to(&source, &target, root, &names)
                .unwrap_or_else(|| markdown_link_to(root, &target));
            assert_eq!(
                names.resolve(&source, &note_links(&text)[0].target),
                Some(target.as_path())
            );
        }
    }

    #[test]
    fn index_lists_backlinks() {
        let names = names(&["/w/a.md", "/w/b.md", "/w/c.md"]);
        let mut sources = HashMap::new();
        sources.insert(
            PathBuf::from("/w/a.md"),
            entry("[[c]] and [[c]] again\n[c](c.md)\n[[a]]"),
        );
        sources.insert(PathBuf::from("/w/b.md"), entry("nothing"));
        let index = LinkIndex::from_sources(sources, names);
        let back = index.backlinks(Path::new("/w/c.md"));
        // One row per line, and a note's link to itself isn't listed.
        assert_eq!(back.iter().map(|b| b.line).collect::<Vec<_>>(), vec![0, 1]);
        assert!(index.backlinks(Path::new("/w/a.md")).is_empty());
    }

    #[test]
    fn links_kept_from_one_note_are_capped() {
        let links = note_links(&"[[a]]\n".repeat(MAX_LINKS_PER_NOTE + 10));
        assert_eq!(links.len(), MAX_LINKS_PER_NOTE);
    }

    /// The cap holds inside a line too: a note that is one long line of links
    /// used to keep every one of them.
    #[test]
    fn links_on_one_long_line_are_capped() {
        let line = "[[a]] [b](b.md) ".repeat(MAX_LINKS_PER_NOTE);
        let links = note_links(&line);
        assert_eq!(links.len(), MAX_LINKS_PER_NOTE);
        // The ones kept are the first, with their places and snippets filled in.
        assert_eq!(links[0].range, 0..5);
        assert_eq!(links[1].range, 6..15);
        let last = links.last().unwrap();
        assert_eq!(last.line, 0);
        assert!(!last.snippet.is_empty());

        // A short line after the cap adds nothing.
        let links = note_links(&format!("{line}\n[[c]]\n"));
        assert_eq!(links.len(), MAX_LINKS_PER_NOTE);
    }

    /// A long line of openers that never close used to be searched to its end
    /// from every one of them: minutes for a few hundred KB, hours for more.
    #[test]
    fn unclosed_brackets_on_a_long_line_stay_fast() {
        let start = std::time::Instant::now();
        for unit in ["[[", "[a ", "[a](<", "[a](b \"", "[a](b(", "[[1,2],3],"] {
            let text = format!("{}\n[[Plan]] and [b](b.md)\n", unit.repeat(100_000));
            // The line after it is still read in full.
            assert_eq!(note_links(&text).len(), 2, "{unit}");
        }
        // Far above what it takes, far below what it took.
        assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
    }

    #[test]
    fn wiki_links_end_at_the_first_double_bracket() {
        for (text, end) in [
            ("[[a]]", Some(5)),
            ("[[a]]]", Some(5)),
            ("[[a] ]]", None),
            ("[[a[b]]", None),
            ("[[a", None),
            ("[[a]", None),
            ("[[]]", None),
        ] {
            assert_eq!(wiki_link(text, 0).map(|(end, _)| end), end, "{text}");
        }
    }

    #[test]
    fn build_reads_only_changed_notes() {
        let dir = std::env::temp_dir().join(format!("litemark-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.md");
        let b = dir.join("b.md");
        std::fs::write(&a, "[[b]]").unwrap();
        std::fs::write(&b, "hello").unwrap();
        let notes = vec![a.clone(), b.clone()];
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let read = |p: &Path| {
            reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::fs::read_to_string(p).ok()
        };
        let first = build_link_index(&notes, &HashMap::new(), &HashSet::new(), read);
        assert_eq!(first.backlinks(&b).len(), 1);
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2);

        let second = build_link_index(&notes, &first.sources, &HashSet::new(), read);
        assert_eq!(
            reads.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "nothing changed"
        );
        assert_eq!(second.backlinks(&b).len(), 1);

        let force: HashSet<PathBuf> = [normalize_path(&a)].into();
        let third = build_link_index(&notes, &second.sources, &force, |p: &Path| {
            (p == a)
                .then(|| "no link now".to_string())
                .or_else(|| read(p))
        });
        assert!(third.backlinks(&b).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Wall-clock limit: flaky on slow CI runners. CI runs it on its own
    // (allowed to fail). The plan's target is under 1 s for 5,000 notes.
    #[test]
    #[ignore = "timing"]
    fn link_index_builds_fast_on_5000_notes() {
        use std::fmt::Write;
        use std::time::Instant;
        let dir = std::env::temp_dir().join(format!("litemark-links-5k-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut notes = Vec::with_capacity(5000);
        for i in 0..5000usize {
            let folder = dir.join(format!("area {}", i / 100));
            if i % 100 == 0 {
                std::fs::create_dir_all(&folder).unwrap();
            }
            let mut text = format!("# Note {i}\n\n");
            for line in 0..40usize {
                let other = (i * 7 + line * 13) % 5000;
                match line % 8 {
                    0 => {
                        let _ = writeln!(text, "See [[note {other}]] for the details.");
                    }
                    4 => {
                        let _ = writeln!(
                            text,
                            "Also [this one](../area%20{}/note%20{other}.md), line {line}.",
                            other / 100
                        );
                    }
                    _ => {
                        let _ = writeln!(
                            text,
                            "Plain text on line {line} of note {i}, nothing to link."
                        );
                    }
                }
            }
            let path = folder.join(format!("note {i}.md"));
            std::fs::write(&path, text).unwrap();
            notes.push(path);
        }
        let read = |p: &Path| std::fs::read_to_string(p).ok();

        let start = Instant::now();
        let first = build_link_index(&notes, &HashMap::new(), &HashSet::new(), read);
        let cold = start.elapsed();

        let start = Instant::now();
        let again = build_link_index(&notes, &first.sources, &HashSet::new(), read);
        let warm = start.elapsed();

        let target = normalize_path(&notes[7]);
        let start = Instant::now();
        let back = again.backlinks(&target).len();
        let lookup = start.elapsed();
        eprintln!(
            "5,000 notes: first build {cold:?}, rebuild {warm:?}, backlinks {lookup:?} ({back})"
        );
        let _ = std::fs::remove_dir_all(&dir);

        assert!(back > 0);
        let max_ms = if cfg!(debug_assertions) {
            10_000
        } else {
            1_000
        };
        assert!(cold.as_millis() < max_ms, "first build took {cold:?}");
        assert!(warm < cold, "a rebuild with nothing changed reads no notes");
        assert!(lookup.as_millis() < 50, "backlinks took {lookup:?}");
    }

    #[test]
    fn finds_the_wiki_link_under_a_click() {
        let text = "a\nsee [[Plan#Next steps|the plan]] and [[Other]]\nz";
        let at = text.find("the plan").unwrap();
        assert_eq!(
            wiki_link_at(text, at),
            Some(("Plan".into(), Some("Next steps".into())))
        );
        let at = text.find("Other").unwrap();
        assert_eq!(wiki_link_at(text, at), Some(("Other".into(), None)));
        assert_eq!(wiki_link_at(text, text.find("see").unwrap()), None);
        assert_eq!(wiki_link_at("\\[[No]]", 4), None);
    }

    #[test]
    fn wiki_link_at_handles_triple_brackets_and_backslash_parity() {
        // `[[[Note]]]` matches `[[Note]]` (consistent with `links_in_line`).
        let triple = "[[[Note]]]";
        assert_eq!(wiki_link_at(triple, 0), None);
        assert_eq!(
            wiki_link_at(triple, triple.find("Note").unwrap()),
            Some(("Note".into(), None))
        );
        assert_eq!(targets(triple), vec![wiki("Note")]);

        // Odd preceding backslashes escape `[[`; even backslashes do not.
        assert_eq!(wiki_link_at("\\[[Note]]", 4), None);
        assert_eq!(wiki_link_at("\\\\\\[[Note]]", 6), None);
        assert_eq!(wiki_link_at("\\\\[[Note]]", 5), Some(("Note".into(), None)));
        assert_eq!(
            wiki_link_at("\\\\\\\\[[Note]]", 7),
            Some(("Note".into(), None))
        );
        assert_eq!(targets("\\\\[[Note]]"), vec![wiki("Note")]);
        assert!(targets("\\\\\\[[Note]]").is_empty());

        // `\[[[Note]]]` escapes the outer `[` and leaves `[[Note]]`.
        let escaped_outer = "\\[[[Note]]]";
        assert_eq!(
            wiki_link_at(escaped_outer, escaped_outer.find("Note").unwrap()),
            Some(("Note".into(), None))
        );
        assert_eq!(targets(escaped_outer), vec![wiki("Note")]);
    }

    #[test]
    fn a_wiki_link_followed_by_a_colon_is_not_a_definition() {
        assert_eq!(targets("[[Project]]: status update"), vec![wiki("Project")]);
        assert_eq!(targets("[a](a.md) see [b]: x"), vec![path("a.md")]);
        // Real definitions still count, escapes included.
        assert_eq!(targets("[ref]: other.md"), vec![path("other.md")]);
        assert_eq!(targets("  [a\\]b]: <my note.md>"), vec![path("my note.md")]);
        // Not definitions: a nested bracket, a blank label, a gap before `:`.
        assert!(targets("[a[b]]: x.md").is_empty());
        assert!(targets("[ ]: x.md").is_empty());
        assert!(targets("[a] : x.md").is_empty());
    }

    #[test]
    fn reference_definition_rejects_prose_and_invalid_destinations_but_keeps_valid_titles() {
        // Prose lines starting with `[tag]:` must not swallow real links.
        assert_eq!(targets("[Q1]: [[Roadmap]]"), vec![wiki("Roadmap")]);
        assert_eq!(
            targets("[TODO]: review [[Beta Plan]] and [notes](notes.md)"),
            vec![wiki("Beta Plan"), path("notes.md")]
        );
        assert_eq!(targets("[ref]: [bar](bar.md)"), vec![path("bar.md")]);

        // Unclosed `<...>` or unescaped `<` inside `<...>` are not valid definitions.
        assert!(targets("[ref]: <unclosed.md").is_empty());
        assert_eq!(targets("[ref]: <unclosed and [[Note]]"), vec![wiki("Note")]);
        assert!(targets("[ref]: <a <b.md>").is_empty());
        assert_eq!(targets("[ref]: <a \\<b.md>"), vec![path("a \\<b.md")]);

        // Valid CommonMark reference definitions with and without titles.
        assert_eq!(targets("[a]: a.md   \t"), vec![path("a.md")]);
        assert_eq!(targets("[a]: a.md \"Title\""), vec![path("a.md")]);
        assert_eq!(
            targets("[a]: a.md \"Title with \\\"quote\\\"\"  "),
            vec![path("a.md")]
        );
        assert_eq!(
            targets("[a]: a.md 'Single \\'title\\''"),
            vec![path("a.md")]
        );
        assert_eq!(targets("[a]: a.md (Paren title)"), vec![path("a.md")]);
        assert_eq!(
            targets("[a]: a.md (Escaped \\(paren\\) title)"),
            vec![path("a.md")]
        );
        assert_eq!(
            targets("[a]: <my note.md> \"Quoted Title\""),
            vec![path("my note.md")]
        );

        // Invalid title tails fall back to normal scanning.
        assert_eq!(
            targets("[a]: a.md (nested (paren)) [[Other]]"),
            vec![wiki("Other")]
        );
        assert_eq!(
            targets("[a]: a.md \"Title\" extra [[Other]]"),
            vec![wiki("Other")]
        );
        assert_eq!(
            targets("[a]: <a.md>\"NoSpace\" [[Other]]"),
            vec![wiki("Other")]
        );
        assert_eq!(
            targets("[a]: a.md \"unclosed [[Other]]"),
            vec![wiki("Other")]
        );
    }

    #[test]
    fn picker_links_round_trip_for_names_with_special_characters() {
        let notes = [
            "/w/Meeting #3.md",
            "/w/sub/a|b.md",
            "/w/sub/[draft] plan.md",
            "/w/100% done.md",
            "/w/My%20Note.md",
            "/w/Q&A (old).md",
        ];
        let names = names(&notes);
        let root = Path::new("/w");
        let source = Path::new("/w/sub/s.md");
        for target in notes {
            let target = Path::new(target);
            // Markdown style: read back and resolved to the same note.
            let text = markdown_link_to(source.parent().unwrap(), target);
            let links = note_links(&text);
            assert_eq!(links.len(), 1, "{text}");
            assert_eq!(&text[links[0].range.clone()], text, "{text}");
            assert_eq!(
                names.resolve(source, &links[0].target),
                Some(target),
                "{text}"
            );
            // The click handler cuts at `#` and decodes the same way.
            match crate::services::link_policy::link_action(
                match &links[0].target {
                    LinkTarget::Path(dest) => dest,
                    LinkTarget::Wiki(_) => unreachable!(),
                },
                source.parent(),
            ) {
                crate::services::link_policy::LinkAction::Note { path, heading } => {
                    assert_eq!(normalize_path(&path), target, "{text}");
                    assert_eq!(heading, None, "{text}");
                }
                other => panic!("{text}: {other:?}"),
            }
            // Wiki style: either a wiki link that resolves back, or none
            // (the picker then writes the Markdown link above).
            if let Some(wiki_text) = wiki_link_to(source, target, root, &names) {
                let links = note_links(&wiki_text);
                assert_eq!(links.len(), 1, "{wiki_text}");
                assert_eq!(
                    names.resolve(source, &links[0].target),
                    Some(target),
                    "{wiki_text}"
                );
            }
        }
        let wiki_for = |target: &str| wiki_link_to(source, Path::new(target), root, &names);
        assert_eq!(wiki_for("/w/Meeting #3.md"), None);
        assert_eq!(wiki_for("/w/sub/a|b.md"), None);
        assert_eq!(wiki_for("/w/sub/[draft] plan.md"), None);
        assert_eq!(
            wiki_for("/w/100% done.md").as_deref(),
            Some("[[100% done]]")
        );
        assert_eq!(
            markdown_link_to(Path::new("/w"), Path::new("/w/Meeting #3.md")),
            "[Meeting #3](Meeting%20%233.md)"
        );
        // A wiki name the parser would split never resolves.
        assert_eq!(names.resolve(source, &wiki("Meeting #3")), None);
    }

    fn many_links_line(count: usize) -> String {
        let mut line = String::with_capacity(count * 16);
        for i in 0..count {
            if i % 2 == 0 {
                line.push_str(&format!("[[n{}]] ", i % 50));
            } else {
                line.push_str(&format!("[n](n{}.md) ", i % 50));
            }
        }
        line
    }

    #[test]
    fn one_line_with_many_links_is_indexed() {
        let line = many_links_line(20_000);
        let links = note_links(&line);
        assert_eq!(links.len(), 20_000);
        for link in [&links[0], &links[9_999], &links[19_999]] {
            assert!(link.snippet.chars().count() <= SNIPPET_CHARS + 2);
        }
        assert!(
            links[0].snippet.starts_with("n0 n n2"),
            "{}",
            links[0].snippet
        );
        assert!(links[19_999].snippet.starts_with('…'));
        assert!(!links[19_999].snippet.ends_with('…'));
    }

    // Wall-clock limit: flaky on slow CI runners.
    #[test]
    #[ignore = "timing"]
    fn one_line_with_many_links_builds_fast() {
        use std::time::Instant;
        let line = many_links_line(20_000);
        let start = Instant::now();
        let links = note_links(&line);
        let took = start.elapsed();
        eprintln!("20,000 links on one line: {took:?}");
        assert_eq!(links.len(), 20_000);
        let max_ms = if cfg!(debug_assertions) { 2_000 } else { 200 };
        assert!(took.as_millis() < max_ms, "took {took:?}");
    }

    #[test]
    fn link_text_for_the_picker() {
        assert_eq!(
            markdown_link_to(Path::new("/w/sub"), Path::new("/w/My Notes (old).md")),
            "[My Notes (old)](../My%20Notes%20%28old%29.md)"
        );
        assert_eq!(
            markdown_link_to(Path::new("/w"), Path::new("/w/a/b.md")),
            "[b](a/b.md)"
        );
        let names = names(&["/w/plan.md", "/w/work/plan.md", "/w/solo.md"]);
        let root = Path::new("/w");
        let source = Path::new("/w/work/s.md");
        let link = |target: &str| wiki_link_to(source, Path::new(target), root, &names);
        assert_eq!(link("/w/solo.md").as_deref(), Some("[[solo]]"));
        assert_eq!(link("/w/work/plan.md").as_deref(), Some("[[plan]]"));
        // The same-folder `plan` wins `[[plan]]`, and nothing names the top
        // one: the picker falls back to a Markdown link.
        assert_eq!(link("/w/plan.md"), None);
        // From elsewhere, a note in a folder gets its folder.
        let other = Path::new("/w/s.md");
        assert_eq!(
            wiki_link_to(other, Path::new("/w/work/plan.md"), root, &names).as_deref(),
            Some("[[work/plan]]")
        );
    }

    #[test]
    fn markdown_link_to_a_name_with_a_colon_stays_a_file() {
        let link = markdown_link_to(Path::new("/w"), Path::new("/w/Notes: Q4.md"));
        assert_eq!(link, "[Notes: Q4](./Notes:%20Q4.md)");
        assert_eq!(targets(&link), vec![path("./Notes:%20Q4.md")]);
        assert_eq!(
            markdown_link_to(Path::new("/w"), Path::new("/w/a:b/c.md")),
            "[c](./a:b/c.md)"
        );
        assert_eq!(
            markdown_link_to(Path::new("/w/sub"), Path::new("/w/a:b.md")),
            "[a:b](../a:b.md)"
        );
    }

    #[test]
    fn normalize_path_keeps_leading_parents_and_the_root() {
        assert_eq!(
            normalize_path(Path::new("../../a.md")),
            PathBuf::from("../../a.md")
        );
        assert_eq!(
            normalize_path(Path::new("a/../../b.md")),
            PathBuf::from("../b.md")
        );
        assert_eq!(
            normalize_path(Path::new("/w/../../w/b.md")),
            PathBuf::from("/w/b.md")
        );
        assert_eq!(
            normalize_path(Path::new("/w/./x/../b.md")),
            PathBuf::from("/w/b.md")
        );
    }

    #[test]
    fn a_byte_order_mark_hides_no_fence_and_shifts_no_column() {
        let text = "\u{feff}```\n[[Inside]]\n```\n[[After]]\n";
        assert_eq!(targets(text), vec![wiki("After")]);
        let links = note_links("\u{feff}See [[Plan]]\n");
        assert_eq!((links[0].line, links[0].col), (0, 4));
    }

    #[test]
    fn inline_link_needs_a_title_or_its_closing_paren() {
        assert_eq!(
            targets("Check [item](unclosed \u{2014} see [real](real.md)"),
            vec![path("real.md")]
        );
        let text = "[plan](plan.md \"v1 (final)\") and [[Next]]";
        let links = note_links(text);
        assert_eq!(
            &text[links[0].range.clone()],
            "[plan](plan.md \"v1 (final)\")"
        );
        assert_eq!(links[1].target, wiki("Next"));
        assert_eq!(
            targets("[a](a.md 'x') [b](b.md (y))"),
            vec![path("a.md"), path("b.md")]
        );
    }

    #[test]
    fn an_explicit_extension_picks_that_file() {
        let names = names(&["/w/plan.md", "/w/plan.markdown"]);
        let source = Path::new("/w/a.md");
        let resolve = |name: &str| names.resolve(source, &wiki(name)).map(Path::to_path_buf);
        assert_eq!(resolve("plan.md"), Some(PathBuf::from("/w/plan.md")));
        assert_eq!(
            resolve("plan.markdown"),
            Some(PathBuf::from("/w/plan.markdown"))
        );
    }

    #[test]
    fn one_line_linking_a_note_twice_is_one_backlink() {
        let names = names(&["/w/alpha.md", "/w/beta.md", "/w/a.md"]);
        let source = PathBuf::from("/w/a.md");
        let mut by_target = FxHashMap::default();
        let mut join_buf = PathBuf::new();
        let mut norm_buf = PathBuf::new();
        let links = note_links("Compare [[alpha]] with [[beta]], then update [[alpha]].\n");
        add_backlinks(
            &mut by_target,
            &source,
            &links,
            &names,
            &mut join_buf,
            &mut norm_buf,
        );
        assert_eq!(by_target[Path::new("/w/alpha.md")].len(), 1);
        assert_eq!(by_target[Path::new("/w/beta.md")].len(), 1);
    }

    #[test]
    fn build_link_index_with_names_skips_relink_when_unchanged() {
        let dir = std::env::temp_dir().join(format!("litemark-links-inc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.md");
        let b = dir.join("b.md");
        std::fs::write(&a, "[[b]]").unwrap();
        std::fs::write(&b, "plain").unwrap();
        let notes = vec![a.clone(), b.clone()];
        let shared_names = Arc::new(NoteNames::new(notes.iter().map(PathBuf::as_path)));
        let read = |p: &Path| std::fs::read_to_string(p).ok();

        let first = build_link_index_with_names(
            &notes,
            &Arc::default(),
            Arc::clone(&shared_names),
            &HashSet::new(),
            read,
        );
        assert_eq!(first.backlinks(&b).len(), 1);
        assert!(Arc::ptr_eq(&first.names, &shared_names));

        // Second build with same names and no changed files preserves backlinks.
        let second = build_link_index_with_names(
            &notes,
            &first,
            Arc::clone(&shared_names),
            &HashSet::new(),
            read,
        );
        assert_eq!(second.backlinks(&b).len(), 1);
        assert!(Arc::ptr_eq(&second.names, &shared_names));
        // Nothing changed: the same index comes back, not a copy.
        assert!(Arc::ptr_eq(&second, &first));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_links_with_doubled_slashes_after_dot_dot_resolve_like_a_full_join() {
        let names = names(&[
            "/w/a.md",
            "/w/sub/b.md",
            "/w/sub/deep/c.md",
            "/a.md",
            "/b.md",
        ]);
        let source = Path::new("/w/sub/deep/c.md");
        for (rel, want) in [
            ("..//b.md", "/w/sub/b.md"),
            ("..///b.md", "/w/sub/b.md"),
            ("../..//a.md", "/w/a.md"),
            ("..//..//a.md", "/w/a.md"),
            ("..//../a.md", "/w/a.md"),
        ] {
            assert_eq!(
                names.resolve(source, &LinkTarget::Path(rel.into())),
                Some(Path::new(want)),
                "{rel}"
            );
        }
    }

    #[test]
    fn relative_path_lookup_matches_normalizing_the_full_join() {
        let mut notes = vec!["/a.md".to_string(), "/b.md".to_string()];
        for dir in ["/w", "/w/sub", "/w/sub/deep"] {
            for file in ["a.md", "b.md"] {
                notes.push(format!("{dir}/{file}"));
            }
        }
        let refs: Vec<&str> = notes.iter().map(String::as_str).collect();
        let names = names(&refs);
        let parts = ["..", "..", ".", "", "sub", "deep", "w", "a.md", "b.md"];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let (mut join_buf, mut norm_buf) = (PathBuf::new(), PathBuf::new());
        for _ in 0..20_000 {
            let dir = Path::new(["/w", "/w/sub", "/w/sub/deep", "/"][next(4)]);
            let mut rel = String::new();
            for i in 0..1 + next(5) {
                if i > 0 {
                    rel.push('/');
                }
                rel.push_str(parts[next(parts.len())]);
            }
            let got = names.lookup_joined(dir, &rel, &mut join_buf, &mut norm_buf);
            let want = names.lookup_arc(&normalize_path(&dir.join(&rel)));
            assert_eq!(got, want, "dir {dir:?} rel {rel:?}");
        }
    }
}
