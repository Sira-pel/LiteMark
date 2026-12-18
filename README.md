<p align="center">
  <img src="assets/icons/litemark.svg" alt="LiteMark logo" width="96">
</p>

<h1 align="center">LiteMark</h1>

<p align="center">
  <b>A fast, native Markdown editor and note-taking app for Windows, macOS and Linux.</b><br>
  Native speed. Plain files. Nothing in your way.
</p>

<p align="center">
  <a href="https://github.com/Sira-pel/LiteMark/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/Sira-pel/LiteMark?include_prereleases&label=release"></a>
  <a href="https://github.com/Sira-pel/LiteMark/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/Sira-pel/LiteMark/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-blue"></a>
  <img alt="Windows, macOS, Linux" src="https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux-lightgrey">
  <img alt="Built with Rust" src="https://img.shields.io/badge/built%20with-Rust-orange">
</p>

<p align="center">
  <a href="#download"><b>Download</b></a> ·
  <a href="#why-litemark">Why LiteMark</a> ·
  <a href="#features">Features</a> ·
  <a href="#keyboard-shortcuts">Shortcuts</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshot-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshot-light.png">
    <img src="docs/screenshot-light.png" alt="LiteMark Markdown editor showing a note in WYSIWYG view with the notes sidebar open" width="860">
  </picture>
</p>

LiteMark is a free, open-source Markdown editor and note-taking app. Write in raw Markdown or a WYSIWYG view, link notes together with `[[`, write math and coloured code, keep your notes as plain `.md` files in a local folder, and export them to PDF, HTML or plain text. It is a native desktop app written in Rust and drawn on the GPU, and it works fully offline.

> [!WARNING]
> **Beta (0.x).** LiteMark works, but it has had little testing outside the author's machine. Keep backups of important notes and please [report bugs](https://github.com/Sira-pel/LiteMark/issues).

## Why LiteMark

### ⚡ Truly native
LiteMark is written in Rust on [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui), the GPU-accelerated UI framework behind the Zed editor. Every frame is drawn directly on your graphics card, so scrolling, typing and switching notes feel immediate.

### 📄 Big files stay usable
LiteMark is tested with notes of several megabytes, up to about 15 MB and 80,000 blocks, in both raw and WYSIWYG view. Off-screen content is not laid out or painted, and long runs of lines are styled line by line so typing stays responsive. Paste in a long log, a book draft or a data dump and keep working.

Check it on your own machine: **Settings → Run speed test** opens a generated 15 MB note, scrolls through it, switches views, jumps through the outline, searches and types, then shows how long each step took. **Show speed overlay** keeps frame time, fps and memory in the corner while you work, and `litemark --speed-test` prints the results in a terminal.

### 📁 Your folder stays clean
Notes are ordinary `.md` files, and LiteMark keeps its own settings in your system's app-config folder, so your notes folder holds only your notes. Pasted or dropped images are saved to an `assets/` folder next to the note and linked with standard Markdown, so every other editor can read them too.

### 🔁 One keystroke between raw and WYSIWYG
<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>M</kbd> flips the same document between the Markdown source and a formatted view. Write comfortably, then check the exact Markdown whenever you want.

### 🗒️ A notepad too
LiteMark also opens plain `.txt` files and reads PDFs as text, so one app covers your notes and your quick text edits.

### 🔒 Free, open source, offline
MIT licensed. No account, no sign-in, no telemetry, no paid tier. The only network request is an optional update check that you can turn off.

## Download

| Platform | Package |
| --- | --- |
| Windows (x64) | [LiteMark-windows-x64-setup.exe](https://github.com/Sira-pel/LiteMark/releases/latest/download/LiteMark-windows-x64-setup.exe) |
| macOS (Apple silicon) | [LiteMark-macos-arm64.dmg](https://github.com/Sira-pel/LiteMark/releases/latest/download/LiteMark-macos-arm64.dmg) |
| macOS (Intel) | [LiteMark-macos-x64.dmg](https://github.com/Sira-pel/LiteMark/releases/latest/download/LiteMark-macos-x64.dmg) |
| Linux (Debian/Ubuntu) | [litemark_amd64.deb](https://github.com/Sira-pel/LiteMark/releases/latest/download/litemark_amd64.deb) |

All versions are on the [Releases page](https://github.com/Sira-pel/LiteMark/releases).

<details>
<summary><b>First launch: unsigned build warnings and install notes</b></summary>

- **Windows:** run the installer. It installs for your user by default. It is not code-signed, so SmartScreen may warn: choose "More info", then "Run anyway".
- **macOS:** open the `.dmg` and drag LiteMark to Applications. The app is not notarized, so the first time, right-click it and choose Open.
- **Linux:** `sudo apt install ./litemark_amd64.deb`. To update, install the newer package the same way. Your notes and settings are kept. Open and save dialogs need `xdg-desktop-portal` with a GTK or GNOME backend.

Windows and macOS builds are produced by CI and have had little hands-on testing.

</details>

## Features

**Writing**
- Raw Markdown and WYSIWYG views of the same document.
- Headings 1–6, bold, italic, underline, strikethrough, highlight, links, lists, task lists, quotes, inline code, code blocks and tables.
- Math formulas in KaTeX syntax: inline `$...$`, `$$...$$` blocks and ```` ```math ```` blocks are drawn as math. Put the caret on a formula to edit its source.
- Code blocks coloured in 15 languages (Rust, Python, JavaScript, TypeScript, JSON, HTML, CSS, Bash, C, C++, Java, Go, SQL, YAML, Markdown), with a Copy button on each block.
- Paste a URL over selected text to turn it into a link.
- Paste or drop images straight into a note.
- Optional line numbers in raw view.

**Finding things**
- Quick open: jump to any note by name (<kbd>Ctrl</kbd>+<kbd>P</kbd>).
- Search inside all your notes (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>F</kbd>).
- Document outline for long notes (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd>).
- Find and replace, with match case.

**Linking notes**
- Type `[[` to pick a note and insert a link to it: a relative Markdown link by default, or a `[[wiki]]` link after pressing <kbd>Tab</kbd> in the picker. LiteMark remembers your choice.
- `[[Note]]`, `[[Note#Heading]]` and `[[Note|alias]]` links open with <kbd>Ctrl</kbd>+click in WYSIWYG view.
- A **Linked from** list under the outline shows every note that links to the open one. Click a row to open that note at the link.

**Organizing**
- Notes sidebar: create, rename, duplicate, move and trash notes and folders. Notes live in `~/Documents/LiteMark` by default.
- Tabs, restored the next time you open the app.

**Files**
- Open `.md`, `.txt` and `.pdf` (as extracted text).
- Export to PDF, HTML, Markdown or plain text. HTML export draws formulas as SVG and keeps code colours; PDF export keeps code colours.
- Safe saving: writes go to a temporary file and are renamed into place.
- Notices when another program changes or deletes an open note.

**Comfort**
- Dark, light or system theme; zoom; word wrap; zen mode.
- Undo and redo, and a full shortcut list on <kbd>F1</kbd>.
- A built-in speed test and an optional speed overlay, both in Settings.

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> | Quick open a note |
| <kbd>Ctrl</kbd>+<kbd>N</kbd> / <kbd>Ctrl</kbd>+<kbd>T</kbd> | New note / new tab |
| <kbd>Ctrl</kbd>+<kbd>S</kbd> | Save |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>F</kbd> | Find in note / search all notes |
| <kbd>Ctrl</kbd>+<kbd>B</kbd> / <kbd>I</kbd> / <kbd>U</kbd> | Bold / italic / underline |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>M</kbd> | Toggle raw and WYSIWYG |
| <kbd>[</kbd><kbd>[</kbd> | Link to another note |
| <kbd>Ctrl</kbd>+<kbd>\\</kbd> | Toggle the sidebar |
| <kbd>F11</kbd> | Zen mode |

On macOS, <kbd>Cmd</kbd> replaces <kbd>Ctrl</kbd>. Press <kbd>F1</kbd> in the app for everything.

<details>
<summary>All shortcuts</summary>

| Shortcut | Action |
| --- | --- |
| Ctrl+N | New note |
| Ctrl+Shift+N | New folder |
| Ctrl+T | New tab |
| Ctrl+O | Open a file |
| Ctrl+P | Quick open a note by name |
| Ctrl+Shift+F | Search all notes |
| Ctrl+S | Save |
| Ctrl+Shift+S | Save as |
| Ctrl+W | Close the active tab |
| Ctrl+F | Find |
| Ctrl+H (Cmd+Alt+F on macOS) | Find and replace |
| Ctrl+B / I / U | Bold / italic / underline |
| Ctrl+Shift+X | Strikethrough |
| Ctrl+Shift+H | Highlight |
| Ctrl+1 … 6 | Heading 1 … 6 |
| Ctrl+E | Inline code |
| Ctrl+K | Insert a link |
| [[ | Link to another note (Tab in the picker switches Markdown / wiki links) |
| Ctrl+click | Open a link or a [[wiki]] link (WYSIWYG view) |
| Ctrl+Shift+C | Code block |
| Ctrl+Shift+M | Toggle raw and WYSIWYG |
| Ctrl+Shift+L | Toggle line numbers (raw view) |
| Ctrl+Shift+O | Toggle the outline |
| Ctrl+Z | Undo |
| Ctrl+Y or Ctrl+Shift+Z | Redo |
| Ctrl+\ | Toggle the notes sidebar |
| Ctrl+D | Duplicate the selected note (sidebar focused) |
| Delete | Move the selected note or folder to the Trash (sidebar focused; asks first) |
| Ctrl+Backspace / Ctrl+Delete | Delete word left / right (editor) |
| Ctrl+= / Ctrl+- / Ctrl+0 | Zoom in / out / reset |
| F1 | Shortcuts |
| F11 | Zen mode |
| Escape | Leave zen mode, or close a dialog |

</details>

## Privacy

LiteMark works offline. Its only network request is an optional update check against the GitHub Releases API, at most once every 24 hours. No notes, settings or identifiers are sent, and nothing is downloaded automatically. Turn it off under the gear menu ("Check for updates") or with `"check_for_updates": false` in `settings.json`.

## FAQ

**Is LiteMark free?**
Yes. LiteMark is free and open source under the MIT license, with no paid tier.

**Does LiteMark work offline?**
Yes. It needs no account and no internet connection. The only network request is an optional update check, which you can turn off.

**Where are my notes stored?**
As ordinary Markdown (`.md`) files in `~/Documents/LiteMark` by default. If `~/Documents/Notes` already exists, LiteMark uses it as the default. Use **File → Change folder…** to choose a different location. You can open, back up or sync your notes folder with any tool.

**Can LiteMark handle very large Markdown files?**
Yes. It is tested with notes up to about 15 MB in both raw and WYSIWYG view.

**Does LiteMark support math and wiki links?**
Yes. Formulas in KaTeX syntax (`$...$`, `$$...$$` and ```` ```math ````) are drawn as math, and `[[Note]]` links open the note they name. See [Features](#features).

**Can LiteMark export Markdown to PDF?**
Yes. Notes export to PDF, HTML, Markdown or plain text.

## Known limitations

- Opening a PDF shows extracted text only.
- No plugins or graph view.
- `[[wiki]]` links open with Ctrl+click but show as plain text in WYSIWYG view and in exports. The Linked from list follows saved files, so a new link shows up after you save.
- PDF and plain-text export show formulas as their source. Chemistry formulas (`\ce`) are not supported.
- Windows and macOS builds are not code-signed or notarized.
- Updates are not installed automatically; the app only tells you when a new release is out.
- In WYSIWYG view, inline styles (bold, italic and so on) can continue onto the next line, except in a run of more than 64 lines with no blank line between them. There, each line is styled on its own, so typing stays fast in long logs and lists. Exports are not affected.

## Building and contributing

With Rust 1.85+:

```bash
cargo run --release
```

[docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) covers building, packaging and releasing. Bug reports and pull requests are welcome in [Issues](https://github.com/Sira-pel/LiteMark/issues).

## License

MIT. See [LICENSE](LICENSE). Bundled fonts and dependencies keep their own licenses; see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
