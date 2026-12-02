//! Which Markdown link targets the editor may hand to the OS.
//!
//! A link's label can say anything, and `open_url` passes the target to the
//! platform opener (`ShellExecuteW`, `xdg-open`, `open`). Left unchecked, a
//! note from an untrusted source could open a local program, a `\\host\share`
//! path (leaking NTLM credentials on Windows) or a custom protocol handler
//! such as `ms-msdt:`. Only web and email links are opened by the OS; links
//! to other notes are opened inside LiteMark (see [`link_action`]).

/// Schemes the editor opens on Ctrl/Cmd+click.
const ALLOWED_SCHEMES: [&str; 3] = ["http", "https", "mailto"];

/// The target to open, or `None` when the link must not be opened.
///
/// Accepts `http://` and `https://` URLs with a host, and `mailto:` links.
/// Rejects every other scheme, paths (absolute, relative, UNC), bare
/// fragments, and any target with whitespace, control characters or
/// backslashes, which platform openers interpret inconsistently.
pub fn openable_link(raw: &str) -> Option<&str> {
    let url = raw.trim();
    if url.is_empty()
        || url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return None;
    }
    let (scheme, rest) = url.split_once(':')?;
    let scheme_ok = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !scheme_ok {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    if !ALLOWED_SCHEMES.contains(&scheme.as_str()) {
        return None;
    }
    if scheme == "mailto" {
        return (!rest.is_empty()).then_some(url);
    }
    // http(s): require `//` followed by a non-empty host.
    let authority = rest.strip_prefix("//")?;
    let host_end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
    let host = &authority[..host_end];
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    if host.is_empty() || host.starts_with(':') {
        return None;
    }
    Some(url)
}

/// A short, printable form of a blocked target for an error message.
pub fn describe_blocked_link(raw: &str) -> String {
    const MAX_CHARS: usize = 120;
    let shown: String = raw.trim().chars().take(MAX_CHARS).collect();
    let mut shown = shown.escape_debug().to_string();
    if raw.trim().chars().count() > MAX_CHARS {
        shown.push('…');
    }
    shown
}

/// What a Ctrl/Cmd+click on a link does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkAction {
    /// A web or email link, handed to the OS.
    Web(String),
    /// A link to a heading in the same note (`#decisions`).
    Heading(String),
    /// Another note, opened in LiteMark, then scrolled to `heading` if set.
    Note {
        path: std::path::PathBuf,
        heading: Option<String>,
    },
    /// Not opened. The message says why.
    Blocked(String),
}

/// Decide what a click on a link to `raw` does, for a note stored in
/// `base_dir` (relative links resolve from there).
///
/// Links to other notes stay inside LiteMark: the target is opened as a tab,
/// never handed to the OS, and only when it is a note, a code or text file,
/// or a PDF. As for pictures, network paths (`\\host\share`, `//host/x`) are
/// refused before and after percent-decoding, because just reading one
/// makes Windows send the user's credentials to that host.
pub fn link_action(raw: &str, base_dir: Option<&std::path::Path>) -> LinkAction {
    use crate::markdown::image::{has_url_scheme, is_network_path, is_rooted, percent_decode};
    let blocked = || LinkAction::Blocked(describe_blocked_link(raw));
    let target = raw.trim();
    if let Some(url) = openable_link(target) {
        return LinkAction::Web(url.to_string());
    }
    if target.is_empty() || target.chars().any(char::is_control) || has_url_scheme(target) {
        return blocked();
    }
    let (path_part, heading) = match target.split_once('#') {
        Some((path, frag)) => (path, Some(percent_decode(frag)).filter(|f| !f.is_empty())),
        None => (target, None),
    };
    if path_part.is_empty() {
        return match heading {
            Some(heading) => LinkAction::Heading(heading),
            None => blocked(),
        };
    }
    let decoded = percent_decode(path_part);
    if is_network_path(path_part)
        || is_network_path(&decoded)
        || is_drive_relative(path_part)
        || is_drive_relative(&decoded)
        || decoded.chars().any(char::is_control)
    {
        return blocked();
    }
    let decoded_path = std::path::Path::new(&decoded);
    // On Windows, a root without a drive otherwise uses the process's drive.
    #[cfg(windows)]
    if decoded_path.has_root() && !decoded_path.is_absolute() {
        return blocked();
    }
    let path = if decoded_path.is_absolute() || is_rooted(&decoded) {
        std::path::PathBuf::from(&decoded)
    } else {
        match base_dir {
            Some(base) => {
                // A name that really contains `%20` wins over its decoded form.
                let decoded_path = base.join(&decoded);
                let literal = base.join(path_part);
                if decoded != path_part && !decoded_path.exists() && literal.exists() {
                    literal
                } else {
                    decoded_path
                }
            }
            None => return blocked(),
        }
    };
    if !is_linkable_note(&path) {
        return blocked();
    }
    LinkAction::Note { path, heading }
}

/// Windows drive-relative paths like `C:notes.md` (drive letter without a
/// leading slash): `Path::join` discards the base directory and Windows
/// resolves them against the process's current working directory on that drive.
fn is_drive_relative(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && !matches!(bytes.get(2), Some(b'\\' | b'/'))
}

/// Files a link may open in LiteMark: Markdown, plain text, the code files
/// the sidebar can show, and PDFs (shown in LiteMark's own viewer).
fn is_linkable_note(path: &std::path::Path) -> bool {
    use crate::model::FileType;
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    match FileType::from_filename(name) {
        FileType::Markdown | FileType::Code | FileType::Pdf => true,
        FileType::PlainText => name.to_ascii_lowercase().ends_with(".txt"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_web_and_email_links() {
        for url in [
            "https://example.com",
            "http://example.com/path?q=1#frag",
            "HTTPS://Example.com",
            "https://user@example.com:8443/x",
            "https://[::1]/",
            "mailto:someone@example.com",
            "mailto:someone@example.com?subject=Hi",
            "  https://example.com  ",
        ] {
            assert_eq!(openable_link(url), Some(url.trim()), "{url}");
        }
    }

    #[test]
    fn blocks_other_schemes() {
        for url in [
            "file:///C:/Windows/System32/calc.exe",
            "file:///etc/passwd",
            "ms-msdt:/id PCWDiagnostic",
            "search-ms:query=x",
            "vscode://file/x",
            "javascript:alert(1)",
            "data:text/html,hi",
            "smb://host/share",
            "ftp://example.com",
            "c:/Windows/notepad.exe",
        ] {
            assert_eq!(openable_link(url), None, "{url}");
        }
    }

    #[test]
    fn blocks_paths_and_malformed_targets() {
        for url in [
            "",
            "   ",
            "\\\\attacker\\share\\x",
            "//attacker/share",
            "C:\\Windows\\notepad.exe",
            "/usr/bin/xterm",
            "../other.md",
            "notes.md",
            "#heading",
            "www.example.com",
            "http:example.com",
            "https://",
            "https:///path",
            "https://user@/path",
            "https://:80/",
            "https://example.com\\..\\x",
            "https://exa mple.com",
            "https://example.com/\nfile:///x",
            "https://example.com/\u{0}",
            "mailto:",
            "1http://example.com",
        ] {
            assert_eq!(openable_link(url), None, "{url:?}");
        }
    }

    #[test]
    fn blocked_description_is_short_and_printable() {
        assert_eq!(describe_blocked_link("file:///x\n"), "file:///x");
        assert_eq!(describe_blocked_link("a\u{7}b"), "a\\u{7}b");
        let long = "x".repeat(500);
        let shown = describe_blocked_link(&long);
        assert_eq!(shown.chars().count(), 121);
        assert!(shown.ends_with('…'));
    }

    fn note(path: &std::path::Path, heading: Option<&str>) -> LinkAction {
        LinkAction::Note {
            path: path.to_path_buf(),
            heading: heading.map(str::to_string),
        }
    }

    #[test]
    fn note_links_resolve_from_the_notes_folder() {
        let base = std::path::Path::new("/notes/projects");
        assert_eq!(
            link_action("./meeting.md#decisions", Some(base)),
            note(&base.join("meeting.md"), Some("decisions"))
        );
        assert_eq!(
            link_action("../index.md", Some(base)),
            note(&base.join("../index.md"), None)
        );
        assert_eq!(
            link_action("Weekly%20plan.md#next%20steps", Some(base)),
            note(&base.join("Weekly plan.md"), Some("next steps"))
        );
        assert_eq!(
            link_action("todo.txt", Some(base)),
            note(&base.join("todo.txt"), None)
        );
        assert_eq!(
            link_action("report.pdf", Some(base)),
            note(&base.join("report.pdf"), None)
        );
        assert_eq!(
            link_action("C:/notes/a.md", Some(base)),
            note(std::path::Path::new("C:/notes/a.md"), None)
        );
    }

    #[test]
    fn heading_links_and_web_links() {
        assert_eq!(
            link_action("#decisions", None),
            LinkAction::Heading("decisions".into())
        );
        assert_eq!(
            link_action("https://example.com", None),
            LinkAction::Web("https://example.com".into())
        );
        assert_eq!(
            link_action("mailto:a@example.com", None),
            LinkAction::Web("mailto:a@example.com".into())
        );
    }

    #[test]
    fn links_that_must_not_be_followed_are_blocked() {
        let base = Some(std::path::Path::new("/notes"));
        for raw in [
            "",
            "#",
            r"\\attacker\share\x.md",
            "//attacker/share/x.md",
            "%5C%5Cattacker%5Cshare%5Cx.md",
            "C:notes.md",
            "c:sub/notes.md",
            "C%3Anotes.md",
            "file:///C:/notes/a.md",
            "ms-msdt:/id x",
            "javascript:alert(1)",
            "tool.exe",
            "script.bat",
            "folder/",
            "notes\u{0}.md",
        ] {
            assert!(
                matches!(link_action(raw, base), LinkAction::Blocked(_)),
                "{raw:?} must be blocked"
            );
        }
        // A relative link with nowhere to resolve from.
        assert!(matches!(
            link_action("meeting.md", None),
            LinkAction::Blocked(_)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn windows_rooted_paths_without_a_drive_are_blocked() {
        let base = Some(std::path::Path::new(r"D:\workspace"));
        for raw in [
            "/notes/a.md",
            r"\notes\a.md",
            "%2Fnotes/a.md",
            "%5Cnotes/a.md",
        ] {
            assert!(
                matches!(link_action(raw, base), LinkAction::Blocked(_)),
                "{raw:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_absolute_note_paths_do_not_require_a_base() {
        let path = std::path::Path::new("/notes/a.md");
        assert_eq!(link_action("/notes/a.md", None), note(path, None));
    }

    #[test]
    fn parent_components_are_preserved_for_filesystem_resolution() {
        let base = std::path::Path::new("/notes/projects/q4");
        assert_eq!(
            link_action("../../index.md", Some(base)),
            note(&base.join("../../index.md"), None)
        );
        assert_eq!(
            link_action("./a/../b/./c.md", Some(base)),
            note(&base.join("./a/../b/./c.md"), None)
        );
    }
}
