//! Compares everything the editor draws for a set of sample notes with the
//! records in `src/frame_records/`, in both views. A refactor must leave them
//! alone. After a change that is meant to look different, write them again
//! and read the diff:
//!
//! ```text
//! UPDATE_FRAME_RECORDS=1 cargo test frame_record
//! ```

use super::*;
use crate::ui::text_editor::frame_record::{last, start, RecordingTextSystem};
use gpui::{Entity, TestAppContext, TestDispatcher, VisualTestContext};

// `use gpui::*` in this crate re-exports a `test` attribute that is not
// Rust's `#[test]`. Pin the std one so these stay ordinary unit tests.
use ::core::prelude::v1::test as std_test;

const TEXT: &str = "\
# Title with *italic*

Plain **bold**, *italic*, ***both***, ~~gone~~, `code`, ==marked== and <u>under</u>.
A second line with a [link](https://example.com/a_b), <https://auto.example> and &amp; &copy; \\* escapes.

Setext heading
==============

### Third level

---

Caf\u{e9} \u{1f600} \u{65e5}\u{672c}\u{8a9e} \u{1781}\u{17d2}\u{1798}\u{17c2}\u{179a} end.
";

const LISTS: &str = "\
- one
- two with **bold**
  - nested
    1. deep number
- [ ] open task
- [x] done task

3. third
4. fourth

> quoted *text*
> > deeper
>
> - item in a quote

- > quote in an item
";

const CODE: &str = "\
---
title: Front matter
---

```rust
fn main() { /* open
let same = 1;
still a comment */ let x = \"text\"; }
let same = 1;
```

~~~
no language
~~~

    indented code

> ```bash
> echo \"$HOME\" # note
> ```

- item

  ```json
  { \"key\": 1 }
  ```
";

const TABLES: &str = "\
Before.

| Left | Centre | Right |
|:-----|:------:|------:|
| a | **bold** [link](https://example.com) | 1 |
| a much longer cell that has to wrap onto several lines because the column can only take its share of the width of the window | `code` | 22 |
| | x | |

> | in | quote |
> |----|-------|
> | y | z |

After.
";

const PICTURES: &str = "\
Before.

![small](pics/small.svg)

![wide|40](pics/small.svg)

![box|60x60](pics/small.svg)

![missing](pics/none.png)

![remote](https://example.com/a.png)

![one](pics/small.svg) ![two](pics/small.svg) ![three](pics/none.png)

After ![inline](pics/small.svg) text.
";

const MATH: &str = "\
Inline $a^2 + b^2$ and $\\frac{1}{2}$ here.

$$\\sum_{i=0}^{n} i$$

```math
x = y
z = w
```

> ```math
> q = r
> ```

- item

  ```math
  s = t
  ```

Broken $\\frac{1}$ stays.
";

/// One long paragraph, so a row break falls inside the selection.
const WRAPPED: &str = "\
First short line.

This paragraph is long enough to wrap onto several rows in a narrow window, with **bold words that also wrap**, a [link that is long enough to be split between two rows](https://example.com), `inline code` and plain words after it until the end of the paragraph.

- A list item that is also long enough to wrap onto a second row, so the hanging indent of its later rows is recorded too.

Last line.
";

const TABS: &str = "a\tb\n\tindented\r\n\r\nend\twith \u{1f600}\ttabs\n\n\n";

struct Session {
    view: Entity<LiteMarkApp>,
    cx: VisualTestContext,
    content: String,
    record: String,
}

impl Session {
    fn open(content: &str, mode: ViewMode, dir: Option<&Path>) -> Self {
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            Arc::new(RecordingTextSystem),
        );
        let (view, cx) = cx.add_window_view(|_window, cx| {
            let mut app = LiteMarkApp::test_new(content, cx);
            app.settings.view_mode = mode;
            app.settings.theme = ThemeMode::YaruLight;
            app.active_tab_mut().expect("tab").file_path = dir.map(|dir| dir.join("note.md"));
            app
        });
        let cx = cx.clone();
        cx.simulate_resize(size(px(700.0), px(600.0)));
        start();
        let mut session = Self {
            view,
            cx,
            content: content.to_owned(),
            record: String::new(),
        };
        session.redraw();
        session
    }

    /// Draws until pictures and formulas made in the background are in.
    fn redraw(&mut self) {
        for _ in 0..3 {
            self.cx.update(|window, _cx| window.refresh());
            self.cx.run_until_parked();
        }
    }

    /// Changes the app, draws, and adds the frame to the record.
    fn frame(&mut self, name: &str, change: impl FnOnce(&mut LiteMarkApp)) -> &mut Self {
        self.view.update(&mut self.cx, |app, cx| {
            change(app);
            cx.notify();
        });
        self.redraw();
        self.keep(name)
    }

    fn keep(&mut self, name: &str) -> &mut Self {
        let frame = last();
        assert!(!frame.is_empty(), "nothing was drawn for {name}");
        self.record.push_str(&format!("== {name}\n{frame}\n"));
        self
    }

    /// Where `needle` starts in the note.
    fn find(&self, needle: &str) -> usize {
        self.content
            .find(needle)
            .unwrap_or_else(|| panic!("no {needle:?} in the note"))
    }

    /// A frame with the caret at the start of `needle`.
    fn caret(&mut self, needle: &str) -> &mut Self {
        let at = self.find(needle);
        self.frame(&format!("caret at {needle:?}"), |app| {
            app.active_tab_mut().unwrap().place(at, false);
        })
    }

    /// A frame with the pointer resting on the link whose text starts at
    /// `needle`: its tint and tooltip.
    fn point_at_link(&mut self, needle: &str) -> &mut Self {
        let at = self.find(needle);
        let on_link = self.view.read_with(&self.cx, |app, _| {
            let paint = app.editor_paint.borrow();
            let row = paint
                .rows
                .iter()
                .find(|r| (r.byte_start()..r.byte_end()).contains(&at))
                .expect("a row with the link");
            let x = row.shaped.x_for_index(row.source_to_display(at) + 1);
            row.origin + point(x, row.line_height / 2.0)
        });
        self.cx
            .simulate_mouse_move(on_link, None, Modifiers::default());
        self.redraw();
        self.keep(&format!("pointer on {needle:?}"))
    }

    /// A frame with the text from `from` up to `to` selected.
    fn select(&mut self, from: &str, to: &str) -> &mut Self {
        let (start, end) = (self.find(from), self.find(to));
        self.frame(&format!("selected {from:?} to {to:?}"), |app| {
            let tab = app.active_tab_mut().unwrap();
            tab.place(start, false);
            tab.place(end, true);
        })
    }
}

fn record_path(name: &str, mode: ViewMode) -> PathBuf {
    let view = match mode {
        ViewMode::Raw => "raw",
        ViewMode::Wysiwyg => "wysiwyg",
    };
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/frame_records")
        .join(format!("{name}.{view}.txt"))
}

/// Draws the note in both views, once per frame that `frames` asks for, and
/// compares each view's frames with its record.
fn check(name: &str, content: &str, dir: Option<&Path>, frames: impl Fn(&mut Session)) {
    let update = std::env::var_os("UPDATE_FRAME_RECORDS").is_some_and(|value| value == "1");
    let mut wrong = String::new();
    for mode in [ViewMode::Raw, ViewMode::Wysiwyg] {
        let mut session = Session::open(content, mode, dir);
        session.keep("opened");
        frames(&mut session);
        let path = record_path(name, mode);
        if update {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &session.record).unwrap();
            continue;
        }
        let saved = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        if let Some(difference) = first_difference(&saved, &session.record) {
            wrong.push_str(&format!("{}: {difference}\n", path.display()));
        }
    }
    assert!(
        wrong.is_empty(),
        "the editor draws something else than before\n{wrong}\
         If that is intended, run UPDATE_FRAME_RECORDS=1 cargo test frame_record"
    );
}

/// The first line that differs, with the frame it is in.
fn first_difference(saved: &str, drawn: &str) -> Option<String> {
    let mut frame = "";
    let (mut saved, mut drawn) = (saved.lines(), drawn.lines());
    let mut line = 0;
    loop {
        line += 1;
        match (saved.next(), drawn.next()) {
            (None, None) => return None,
            (old, new) if old == new => {
                if let Some(name) = old.and_then(|l| l.strip_prefix("== ")) {
                    frame = name;
                }
            }
            (old, new) => {
                return Some(format!(
                    "line {line}, frame {frame:?}\n  before: {}\n  now:    {}",
                    old.unwrap_or("(nothing)"),
                    new.unwrap_or("(nothing)")
                ));
            }
        }
    }
}

#[std_test]
fn frame_record_text() {
    check("text", TEXT, None, |s| {
        s.caret("italic*\n")
            .caret("bold**")
            .caret("&copy;")
            .caret("end.");
        s.point_at_link("link](");
        s.frame("dark theme", |app| {
            app.settings.theme = ThemeMode::YaruDark;
        });
        s.frame("zoomed, with line numbers", |app| {
            app.settings.zoom_level = 150;
            app.settings.show_line_numbers = true;
        });
    });
}

#[std_test]
fn frame_record_lists() {
    check("lists", LISTS, None, |s| {
        s.caret("nested")
            .caret("done")
            .caret("deeper")
            .select("two", "third");
    });
}

#[std_test]
fn frame_record_code() {
    check("code", CODE, None, |s| {
        s.caret("still a comment")
            .caret("title:")
            .select("no language", "echo");
        // Coloured on a path of its own while text is being composed.
        let marked = s.find("still a comment");
        s.frame("marked text in a comment", |app| {
            let tab = app.active_tab_mut().unwrap();
            tab.place(marked + 5, false);
            tab.marked_range = Some(marked..marked + 5);
        });
    });
}

#[std_test]
fn frame_record_tables() {
    check("tables", TABLES, None, |s| {
        // Inside the wrapped cell, on a row below its first.
        s.caret("share of the width")
            .caret("| | x")
            .select("bold**", "After.");
        let marked = s.find("several lines");
        s.frame("marked text in a cell", |app| {
            let tab = app.active_tab_mut().unwrap();
            tab.place(marked + 7, false);
            tab.marked_range = Some(marked..marked + 7);
        });
        s.frame("narrow note, table off the end", |app| {
            app.active_tab_mut().unwrap().marked_range = None;
            app.settings.zoom_level = 200;
        });
    });
}

#[std_test]
fn frame_record_pictures() {
    let dir = std::env::temp_dir().join(format!("litemark-frame-record-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("pics")).unwrap();
    std::fs::write(
        dir.join("pics").join("small.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><rect width="100" height="50" fill="red"/></svg>"#,
    )
    .unwrap();
    check("pictures", PICTURES, Some(&dir), |s| {
        // Selected whole: outline and resize handle.
        s.select("![small]", "\n\n![wide");
        s.select("![two]", " ![three]");
        let line = s.find("![small]");
        s.frame("picture line shown as text", |app| {
            let tab = app.active_tab_mut().unwrap();
            tab.place(line + 2, false);
            tab.picture_raw_line = Some(line);
        });
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[std_test]
fn frame_record_math() {
    check("math", MATH, None, |s| {
        s.caret("a^2").caret("\\sum").caret("x = y").caret("q = r");
    });
}

#[std_test]
fn frame_record_wrapped() {
    check("wrapped", WRAPPED, None, |s| {
        s.caret("wrap onto several")
            .select("long enough", "`inline code`");
        s.frame("a Find hit", |app| {
            app.show_find_replace = true;
            app.find_term = "long".into();
            app.refresh_find();
        });
        let marked = s.find("narrow window");
        s.frame("marked text", |app| {
            app.show_find_replace = false;
            app.find_term.clear();
            app.refresh_find();
            let tab = app.active_tab_mut().unwrap();
            tab.place(marked + 6, false);
            tab.marked_range = Some(marked..marked + 6);
        });
        s.frame("no word wrap", |app| {
            app.active_tab_mut().unwrap().marked_range = None;
            app.settings.word_wrap = false;
        });
    });
}

#[std_test]
fn frame_record_tabs() {
    check("tabs", TABS, None, |s| {
        s.caret("indented").select("b\n", "with");
    });
}

/// Rows, tables and pictures out of view keep their geometry only.
#[std_test]
fn frame_record_scrolled() {
    let mut note = String::new();
    for i in 0..12 {
        note.push_str(&format!(
            "## Part {i}\n\nSome text for part {i} that wraps in a window as narrow as the one these tests use.\n\n| a | b |\n|---|---|\n| {i} | two |\n\n```rust\nlet part = {i};\n```\n\n"
        ));
    }
    check("scrolled", &note, None, |s| {
        for (name, part) in [("halfway", 0.5), ("at the end", 1.0)] {
            s.frame(name, |app| {
                let max = app.editor_scroll.max_offset().y;
                app.editor_scroll.set_offset(point(px(0.0), -max * part));
            });
        }
        s.caret("Part 6");
    });
}

/// The records only help if a small change shows up in them.
#[std_test]
fn first_difference_names_the_frame_and_both_lines() {
    let saved = "== opened\nrow 0\n\n== caret\nrow 0\nrow 1\n";
    assert_eq!(first_difference(saved, saved), None);
    let found = first_difference(saved, &saved.replace("row 1", "row 2")).unwrap();
    assert!(found.contains("line 6, frame \"caret\""), "{found}");
    assert!(found.contains("before: row 1") && found.contains("now:    row 2"));
    assert!(first_difference(saved, "== opened\nrow 0\n").is_some());
}
