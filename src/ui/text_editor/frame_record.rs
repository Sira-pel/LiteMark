//! Test-only: writes down everything one editor frame is about to draw, as text.
//!
//! The frame is taken before `paint` draws it, so a mistake inside `paint`
//! itself (a list it skips, a wrong order or clip) is not noticed. Add a check
//! of what `paint` draws before changing how it works.
//!
//! `prepaint` fills a [`Prepaint`] and `paint` then empties most of its lists,
//! so nothing outside this module could check the backgrounds, strikes, icons,
//! formulas or pointer areas. `paint` hands each frame to [`note`], which keeps
//! a description of it while a test is recording. The records and the notes
//! they come from are in `src/frame_record_tests.rs`.

use super::*;
use std::fmt::Write as _;

thread_local! {
    /// The last frame, while a test on this thread is recording.
    static LAST: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Starts keeping frames drawn on this thread.
pub(crate) fn start() {
    LAST.with(|last| *last.borrow_mut() = Some(String::new()));
}

/// The last frame drawn since [`start`].
pub(crate) fn last() -> String {
    LAST.with(|last| last.borrow().clone())
        .expect("frame_record::start first")
}

/// Called by `paint` with what it is about to draw.
pub(super) fn note(bounds: Bounds<Pixels>, frame: &Prepaint) {
    LAST.with(|last| {
        if let Some(last) = last.borrow_mut().as_mut() {
            *last = describe(bounds.origin, frame);
        }
    });
}

/// Tells fonts apart, which gpui's own test text system does not: there every
/// font has the same id, so a bold word that lost its weight would go unseen.
/// Characters are as wide as there, except that bold is a tenth wider and the
/// code font a tenth narrower.
pub(crate) struct RecordingTextSystem;

const ITALIC: usize = 1;
const WEIGHT: usize = 10;
const FAMILY: usize = 100_000;

impl RecordingTextSystem {
    fn scale(font: FontId) -> f32 {
        let bold = (font.0 % FAMILY) / WEIGHT >= 600;
        let code = font.0 / FAMILY == 2;
        1.0 + if bold { 0.1 } else { 0.0 } - if code { 0.1 } else { 0.0 }
    }
}

impl PlatformTextSystem for RecordingTextSystem {
    fn add_fonts(&self, fonts: Vec<std::borrow::Cow<'static, [u8]>>) -> gpui::Result<()> {
        NoopTextSystem.add_fonts(fonts)
    }

    fn all_font_names(&self) -> Vec<String> {
        NoopTextSystem.all_font_names()
    }

    fn font_id(&self, font: &Font) -> gpui::Result<FontId> {
        let family = match font.family.as_ref() {
            crate::theme::Theme::FONT_PROSE => 1,
            crate::theme::Theme::FONT_MONO => 2,
            _ => 3,
        };
        let italic = usize::from(font.style != FontStyle::Normal) * ITALIC;
        Ok(FontId(
            family * FAMILY + font.weight.0 as usize * WEIGHT + italic,
        ))
    }

    fn font_metrics(&self, font: FontId) -> FontMetrics {
        NoopTextSystem.font_metrics(font)
    }

    fn typographic_bounds(&self, font: FontId, glyph: GlyphId) -> gpui::Result<Bounds<f32>> {
        NoopTextSystem.typographic_bounds(font, glyph)
    }

    fn advance(&self, font: FontId, glyph: GlyphId) -> gpui::Result<Size<f32>> {
        let mut advance = NoopTextSystem.advance(font, glyph)?;
        advance.width *= Self::scale(font);
        Ok(advance)
    }

    fn glyph_for_char(&self, font: FontId, ch: char) -> Option<GlyphId> {
        NoopTextSystem.glyph_for_char(font, ch)
    }

    fn glyph_raster_bounds(
        &self,
        params: &RenderGlyphParams,
    ) -> gpui::Result<Bounds<DevicePixels>> {
        NoopTextSystem.glyph_raster_bounds(params)
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        bounds: Bounds<DevicePixels>,
    ) -> gpui::Result<(Size<DevicePixels>, Vec<u8>)> {
        NoopTextSystem.rasterize_glyph(params, bounds)
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        let mut line = NoopTextSystem.layout_line(text, font_size, runs);
        line.runs.clear();
        let mut x = px(0.0);
        let mut start = 0;
        for run in runs {
            let mut glyphs = ShapedGlyphs::default();
            for (ix, ch) in text[start..start + run.len].char_indices() {
                let id = GlyphId(ch.len_utf16() as u32);
                glyphs.push(ShapedGlyph {
                    id,
                    position: point(x, px(0.0)),
                    index: start + ix,
                    is_emoji: id.0 == 2,
                });
                x += font_size * (0.6 * id.0 as f32 * Self::scale(run.font_id));
            }
            line.runs.push(ShapedRun {
                font_id: run.font_id,
                glyphs,
            });
            start += run.len;
        }
        line.width = x;
        line
    }

    fn recommended_rendering_mode(&self, font: FontId, size: Pixels) -> TextRenderingMode {
        NoopTextSystem.recommended_rendering_mode(font, size)
    }
}

/// A length with at most two decimals, so float noise doesn't show.
fn num(v: f32) -> String {
    let text = format!("{v:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" { "0" } else { text }.to_owned()
}

fn hex(color: Hsla) -> String {
    let c = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}{:02x}",
        byte(c.r),
        byte(c.g),
        byte(c.b),
        byte(c.a)
    )
}

/// Positions are from the editor's top left corner, so the bars around it can
/// change without touching the records.
struct Frame {
    origin: Point<Pixels>,
}

impl Frame {
    fn at(&self, p: Point<Pixels>) -> String {
        let p = p - self.origin;
        format!("{},{}", num(p.x.into()), num(p.y.into()))
    }

    fn area(&self, b: Bounds<Pixels>) -> String {
        let (w, h) = (b.size.width.into(), b.size.height.into());
        format!("{} {}x{}", self.at(b.origin), num(w), num(h))
    }

    fn quad(&self, q: &PaintQuad) -> String {
        let mut out = format!("{} {}", self.area(q.bounds), hexes(&q.background));
        let radii = [
            q.corner_radii.top_left,
            q.corner_radii.top_right,
            q.corner_radii.bottom_right,
            q.corner_radii.bottom_left,
        ]
        .map(|r| num(r.into()));
        if radii.iter().any(|r| r != "0") {
            let _ = write!(out, " round {}", radii.join("/"));
        }
        let border = [
            q.border_widths.top,
            q.border_widths.right,
            q.border_widths.bottom,
            q.border_widths.left,
        ]
        .map(|w| num(w.into()));
        if border.iter().any(|w| w != "0") {
            let _ = write!(
                out,
                " border {} {} {:?}",
                border.join("/"),
                hex(q.border_color),
                q.border_style
            );
        }
        out
    }

    fn text(&self, line: &ShapedLine) -> String {
        let mut out = format!(
            "{:?} {}px wide {}",
            line.text.as_ref(),
            num(line.font_size.into()),
            num(line.width.into())
        );
        for run in &line.runs {
            let family = ["", "prose", "code", "other"][(run.font_id.0 / FAMILY).min(3)];
            let weight = (run.font_id.0 % FAMILY) / WEIGHT;
            let italic = if run.font_id.0 % WEIGHT == ITALIC {
                " italic"
            } else {
                ""
            };
            let _ = write!(
                out,
                " [{} {family} {weight}{italic}]",
                run.glyphs.iter().count()
            );
        }
        // gpui keeps a line's colours to itself; its `Debug` shows them.
        let debug = hexes(line);
        let runs = debug
            .rsplit_once("decoration_runs: ")
            .map_or("", |(_, runs)| runs);
        let _ = write!(
            out,
            " {}",
            runs.trim_end_matches(" }")
                .replace("DecorationRun { len: ", "")
                .replace(", color: ", " ")
                .replace(", background_color: None", "")
                .replace(", background_color: ", " on ")
                .replace(", underline: None", "")
                .replace(", strikethrough: None", "")
                .replace(" }", "")
        );
        out
    }

    fn map(&self, map: &RowOffsetMap) -> String {
        let mut out = format!("map {}..{}", map.line_start, map.line_end);
        for (display, source, atomic) in map.segments() {
            let _ = write!(
                out,
                " {}..{}={}..{}{}",
                display.start,
                display.end,
                source.start,
                source.end,
                if *atomic { " whole" } else { "" }
            );
        }
        out
    }
}

/// `Debug` with every colour as hex.
fn hexes(value: &impl std::fmt::Debug) -> String {
    let debug = format!("{value:?}");
    let mut out = String::new();
    let mut rest = debug.as_str();
    while let Some(at) = rest.find("Hsla { h: ") {
        let end = at + rest[at..].find(" }").expect("a closed Hsla") + 2;
        let mut parts = rest[at..end]
            .split(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | 'e')))
            .filter_map(|n| n.parse::<f32>().ok());
        let mut part = || parts.next().expect("four numbers in an Hsla");
        let color = hsla(part(), part(), part(), part());
        out.push_str(&rest[..at]);
        out.push_str(&hex(color));
        rest = &rest[end..];
    }
    out + rest
}

fn describe(origin: Point<Pixels>, frame: &Prepaint) -> String {
    // Every field is named, so a new one doesn't compile until it is recorded
    // here or put with the caches at the end.
    let Prepaint {
        rows,
        link_hover,
        checkbox_hits,
        numbers,
        decor_lines,
        check_icons,
        copy_buttons,
        bg_quads,
        quads,
        strike_quads,
        cursor,
        line_height,
        total_height,
        wrap_cols,
        x_offset,
        gutter_box,
        tables,
        images,
        math_paints,
        pictures,
        picture_handle,
        cursor_hitboxes,
        content_top,
        doc_line_count,
        last_row_byte_end,
        above_viewport_delta,
        // Kept between frames, not drawn.
        table_width_cache: _,
        layout_cache: _,
        image_cache: _,
    } = frame;
    let f = Frame { origin };
    let mut out = String::new();
    macro_rules! line {
        ($($arg:tt)*) => { let _ = writeln!(out, $($arg)*); };
    }
    line!(
        "frame line height {} total {} wrap {} indent {} gutter {} top {} lines {} last byte {} moved above {}",
        num((*line_height).into()),
        num((*total_height).into()),
        if *wrap_cols == usize::MAX {
            "off".to_owned()
        } else {
            wrap_cols.to_string()
        },
        num((*x_offset).into()),
        num((*gutter_box).into()),
        num((*content_top - origin.y).into()),
        doc_line_count,
        last_row_byte_end,
        num((*above_viewport_delta).into()),
    );
    for row in rows {
        let mut text = format!(
            "row {} bytes {}..{} at {} high {}",
            row.line_index,
            row.byte_start,
            row.byte_end,
            f.at(row.origin),
            num(row.line_height.into())
        );
        if !row.shaped.text.is_empty() {
            let _ = write!(text, " {}", f.text(&row.shaped));
        }
        if let Some(map) = &row.offset_map {
            let _ = write!(text, " {}", f.map(map));
        }
        line!("{text}");
        if let Some(links) = &row.link_hits {
            line!("  links from {} {:?}", links.0, links.1);
        }
        for cell in &row.cells {
            line!(
                "  cell {:?} inner {:?} box {} text at {}",
                cell.raw_range,
                cell.inner_range,
                f.area(cell.box_bounds),
                f.at(cell.text_origin)
            );
            for l in &cell.lines {
                line!(
                    "    at {} high {} {} {}",
                    f.at(l.text_origin),
                    num(l.line_height.into()),
                    f.text(&l.shaped),
                    f.map(&l.offset_map)
                );
            }
        }
    }
    for (name, quads) in [
        ("behind text", bg_quads),
        ("over background", quads),
        ("strike", strike_quads),
    ] {
        for q in quads {
            line!("{name} {}", f.quad(q));
        }
    }
    if let Some(q) = cursor {
        line!("caret {}", f.quad(q));
    }
    for (name, lines) in [("number", numbers), ("marker", decor_lines)] {
        for (at, high, shaped) in lines {
            line!(
                "{name} at {} high {} {}",
                f.at(*at),
                num((*high).into()),
                f.text(shaped)
            );
        }
    }
    for (bounds, source) in checkbox_hits {
        line!("checkbox {} for {source:?}", f.area(*bounds));
    }
    for (bounds, color) in check_icons {
        line!("check mark {} {}", f.area(*bounds), hex(*color));
    }
    for (icon, color, hit, fence) in copy_buttons {
        line!(
            "copy button {} {} press {} for line {fence}",
            f.area(*icon),
            hex(*color),
            f.area(*hit)
        );
    }
    for (bounds, image) in math_paints {
        let size = image.size(0);
        line!(
            "formula {} from {}x{} pixels",
            f.area(*bounds),
            size.width.0,
            size.height.0
        );
    }
    line!("picture elements {}", images.len());
    for (source, bounds) in pictures {
        line!("picture {source:?} {}", f.area(*bounds));
    }
    if let Some(handle) = picture_handle {
        line!(
            "picture handle {:?} {} clip {} column {}",
            handle.range,
            f.area(handle.bounds),
            f.area(handle.clip),
            num(handle.column.into())
        );
    }
    for table in tables {
        line!("table {:?} {}", table.source, f.area(table.bounds));
        for col in &table.columns {
            line!(
                "  column {} {:?} from {}",
                f.area(col.header_bounds),
                col.align,
                col.anchor
            );
        }
        for row in &table.rows {
            line!(
                "  row {} {} from {:?}",
                row.index,
                f.area(row.bounds),
                row.anchors
            );
        }
    }
    for (style, hitbox) in cursor_hitboxes {
        line!("pointer {style:?} {}", f.area(hitbox.bounds));
    }
    if let Some(hover) = link_hover {
        for bounds in &hover.bounds {
            line!(
                "link tint {} {} opens {}",
                f.area(*bounds),
                hex(hover.tint),
                hover.open_ready
            );
        }
        line!(
            "link tip {} {} border {} line {} {} {}",
            f.area(hover.tip_bounds),
            hex(hover.tip_bg),
            hex(hover.tip_border),
            num(hover.tip_line_h.into()),
            f.text(&hover.tip_url),
            f.text(&hover.tip_hint)
        );
    }
    out
}
