//! Math formulas: `$x$` in a line and `$$x$$` on a line of its own, in
//! KaTeX syntax.
//!
//! The editor and the exports draw formulas through [`MathRenderer`], so the
//! engine behind it can be swapped without touching them. Today that engine
//! is RaTeX (pure Rust, pinned in `Cargo.toml`). A formula it can't read
//! comes back as an error, and the caller shows the formula's source instead.

use std::fmt;

use ratex_layout::{layout, to_display_list, validate_layout, LayoutOptions};
use ratex_types::{Color, DisplayList, MathStyle};

/// Longer formulas are shown as source: they are almost always a stray `$`
/// pair around prose, and laying one out would cost more than it is worth.
pub const MAX_FORMULA_BYTES: usize = 2000;

/// Widest or tallest a formula's picture may be, in device pixels. GPU
/// textures have a size limit (often 16384 px a side) and the editor's
/// atlas makes a texture as big as the picture, so a longer one would
/// crash the app. A formula that would be bigger is drawn smaller to fit.
pub const MAX_RASTER_SIDE: u32 = 8192;

/// Most pixels a formula's picture may have, in device pixels: 4096 x 4096,
/// 64 MB as RGBA. The side limit alone still lets a square formula such as
/// `\rule{300em}{300em}` make a 8190 x 8190 picture (about 268 MB, plus the
/// copies made while it is drawn and decoded). A formula that would have
/// more is drawn smaller to fit, within [`MIN_RASTER_FIT`].
pub const MAX_RASTER_PIXELS: u64 = 4096 * 4096;

/// How far a formula may be shrunk to fit [`MAX_RASTER_SIDE`], as a share
/// of the size asked for. Smaller than this it would be unreadable, so it is
/// an error instead and the editor shows its source.
pub const MIN_RASTER_FIT: f32 = 0.5;

/// Whether a `$x$` formula really ends at its closing `$`, given the byte
/// right after it. As in Pandoc and on GitHub, a closing `$` directly before
/// a digit doesn't close, so `$5 and $10` stays text.
pub fn closes_inline_math(next: Option<&u8>) -> bool {
    !next.is_some_and(u8::is_ascii_digit)
}

/// Whether a code fence's info string marks a ` ```math ` block, whose
/// content is one display formula (as on GitHub).
pub fn is_math_fence(info: &str) -> bool {
    info.split_whitespace()
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("math"))
}

/// Inline (`$x$`, text style) or display (`$$x$$`, display style).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MathMode {
    Inline,
    Display,
}

/// A formula drawn into pixels. `rgba` is straight (not premultiplied)
/// RGBA, `width * height * 4` bytes.
#[derive(Clone)]
pub struct MathRaster {
    pub width: u32,
    pub height: u32,
    /// Pixels from the top edge down to the formula's baseline.
    pub baseline: u32,
    pub rgba: Vec<u8>,
}

impl fmt::Debug for MathRaster {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MathRaster")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("baseline", &self.baseline)
            .finish_non_exhaustive()
    }
}

/// A formula as a standalone SVG, sized in em of the surrounding text.
#[derive(Debug, Clone)]
pub struct MathSvg {
    pub svg: String,
    pub width_em: f64,
    /// Height above the baseline.
    pub height_em: f64,
    /// Depth below the baseline.
    pub depth_em: f64,
}

/// Why a formula could not be drawn, in words for a tooltip or a log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MathError(pub String);

impl fmt::Display for MathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Turns LaTeX into something to show. Implementations must be cheap to
/// share across threads: the editor renders on a background thread.
pub trait MathRenderer: Send + Sync {
    /// Draw `latex` at `px_per_em` pixels per em in `color` (RGBA, 0..=1).
    fn raster(
        &self,
        latex: &str,
        mode: MathMode,
        px_per_em: f32,
        color: [f32; 4],
    ) -> Result<MathRaster, MathError>;

    /// `latex` as an SVG with its glyphs as outlines (no fonts needed to view).
    fn svg(&self, latex: &str, mode: MathMode) -> Result<MathSvg, MathError>;
}

/// The renderer the app uses.
pub fn renderer() -> &'static dyn MathRenderer {
    static RATEX: RatexRenderer = RatexRenderer;
    &RATEX
}

/// The LaTeX inside a formula's source (`$x$` → `x`, `$$x$$` → `x`) and its
/// mode, or `None` when `source` is not wrapped in dollar signs.
pub fn split_formula(source: &str) -> Option<(&str, MathMode)> {
    if let Some(inner) = source
        .strip_prefix("$$")
        .and_then(|rest| rest.strip_suffix("$$"))
    {
        return Some((inner, MathMode::Display));
    }
    source
        .strip_prefix('$')
        .and_then(|rest| rest.strip_suffix('$'))
        .map(|inner| (inner, MathMode::Inline))
}

/// The formula of a line that holds nothing but one `$$ ... $$` formula,
/// which the editor draws as a centered block.
pub fn lone_display_formula(line: &str) -> Option<&str> {
    let text = line.trim();
    let inner = text.strip_prefix("$$")?.strip_suffix("$$")?;
    // `\\$$` is a line break and then the closing `$$`; only `\$$` is escaped.
    let escaped = super::engine::is_escaped_at(inner.as_bytes(), inner.len());
    if inner.trim().is_empty() || inner.contains("$$") || escaped {
        return None;
    }
    Some(inner)
}

/// The pixels per em to draw a formula `width_em` by `height_em` at, so
/// that neither side is wider than [`MAX_RASTER_SIDE`] and the picture has
/// at most [`MAX_RASTER_PIXELS`]: `px_per_em` itself when it fits, else
/// smaller, or an error when it would have to shrink below
/// [`MIN_RASTER_FIT`] of `px_per_em`.
fn fit_font_size(px_per_em: f32, width_em: f32, height_em: f32) -> Result<f32, MathError> {
    // RaTeX rounds each side up to a whole pixel; keep a pixel to spare.
    let limit = (MAX_RASTER_SIDE - 2) as f32;
    let longest = width_em.max(height_em) * px_per_em;
    if !longest.is_finite() {
        return Err(MathError("Formula is too big to draw".into()));
    }
    let mut fitted = px_per_em;
    if longest > limit {
        fitted = px_per_em * (limit / longest);
    }
    // Count the spare pixels in the area too; the 1% margin covers RaTeX
    // rounding each side up, which shrinking doesn't scale down.
    let area = (width_em * fitted + 2.0) * (height_em * fitted + 2.0);
    let max_area = MAX_RASTER_PIXELS as f32;
    if area > max_area {
        fitted *= (max_area / area).sqrt() * 0.99;
    }
    if fitted == px_per_em {
        return Ok(px_per_em);
    }
    if fitted < px_per_em * MIN_RASTER_FIT || fitted < 4.0 {
        return Err(MathError("Formula is too big to draw".into()));
    }
    Ok(fitted)
}

/// RaTeX: parse → lay out → draw.
pub struct RatexRenderer;

impl RatexRenderer {
    fn display_list(latex: &str, mode: MathMode, color: Color) -> Result<DisplayList, MathError> {
        let latex = latex.trim();
        if latex.is_empty() {
            return Err(MathError("Empty formula".into()));
        }
        if latex.len() > MAX_FORMULA_BYTES {
            return Err(MathError("Formula is too long to draw".into()));
        }
        let nodes = ratex_parser::parse(latex).map_err(|e| MathError(e.to_string()))?;
        let style = match mode {
            MathMode::Inline => MathStyle::Text,
            MathMode::Display => MathStyle::Display,
        };
        let options = LayoutOptions::default().with_style(style).with_color(color);
        let root = layout(&nodes, &options);
        validate_layout(&root).map_err(MathError)?;
        let list = to_display_list(&root);
        let finite = list.width.is_finite() && list.height.is_finite() && list.depth.is_finite();
        if !finite || list.width <= 0.0 || list.height + list.depth <= 0.0 {
            return Err(MathError("Formula has nothing to draw".into()));
        }
        Ok(list)
    }
}

impl MathRenderer for RatexRenderer {
    fn raster(
        &self,
        latex: &str,
        mode: MathMode,
        px_per_em: f32,
        color: [f32; 4],
    ) -> Result<MathRaster, MathError> {
        let [r, g, b, a] = color;
        let list = Self::display_list(latex, mode, Color { r, g, b, a })?;
        let font_size = fit_font_size(
            px_per_em.clamp(4.0, 400.0),
            list.width as f32,
            (list.height + list.depth) as f32,
        )?;
        let options = ratex_render::RenderOptions {
            font_size,
            padding: 0.0,
            background_color: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            },
            font_dir: String::new(),
            device_pixel_ratio: 1.0,
        };
        let png = ratex_render::render_to_png(&list, &options).map_err(MathError)?;
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .map_err(|e| MathError(e.to_string()))?
            .to_rgba8();
        let (width, height) = decoded.dimensions();
        if width > MAX_RASTER_SIDE || height > MAX_RASTER_SIDE {
            return Err(MathError("Formula is too big to draw".into()));
        }
        let baseline = ((list.height as f32) * options.font_size)
            .round()
            .clamp(0.0, height as f32) as u32;
        Ok(MathRaster {
            width,
            height,
            baseline,
            rgba: decoded.into_raw(),
        })
    }

    fn svg(&self, latex: &str, mode: MathMode) -> Result<MathSvg, MathError> {
        let black = Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let list = Self::display_list(latex, mode, black)?;
        let options = ratex_svg::SvgOptions {
            font_size: 16.0,
            padding: 0.0,
            stroke_width: 1.0,
            embed_glyphs: true,
            font_dir: String::new(),
        };
        let svg = ratex_svg::render_to_svg(&list, &options);
        Ok(MathSvg {
            svg,
            width_em: list.width,
            height_em: list.height,
            depth_em: list.depth,
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn math_fences_and_closing_dollars() {
        assert!(is_math_fence("math"));
        assert!(is_math_fence(" Math extra"));
        assert!(!is_math_fence("mathematica"));
        assert!(!is_math_fence(""));
        assert!(closes_inline_math(None));
        assert!(closes_inline_math(Some(&b' ')));
        assert!(closes_inline_math(Some(&b'.')));
        assert!(!closes_inline_math(Some(&b'7')));
    }

    use super::*;

    /// Formulas people write in notes, from school algebra to proofs.
    pub(crate) const SAMPLES: &[&str] = &[
        "x^2",
        "e^{i\\pi}+1=0",
        "\\frac{a}{b}",
        "\\frac{-b \\pm \\sqrt{b^2-4ac}}{2a}",
        "\\sqrt[3]{x}",
        "\\sum_{i=1}^{n} i = \\frac{n(n+1)}{2}",
        "\\int_0^\\infty e^{-x^2}\\,dx = \\frac{\\sqrt{\\pi}}{2}",
        "\\lim_{x \\to 0} \\frac{\\sin x}{x} = 1",
        "\\prod_{p} \\frac{1}{1-p^{-s}}",
        "\\alpha + \\beta = \\gamma",
        "\\Delta x \\cdot \\nabla f",
        "a_1, a_2, \\ldots, a_n",
        "\\binom{n}{k}",
        "\\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix}",
        "\\begin{bmatrix} 1 & 0 \\\\ 0 & 1 \\end{bmatrix}",
        "\\begin{cases} x & x \\ge 0 \\\\ -x & x < 0 \\end{cases}",
        "\\begin{aligned} a &= b + c \\\\ &= d \\end{aligned}",
        "\\left( \\frac{a}{b} \\right)^2",
        "\\left\\{ x \\mid x > 0 \\right\\}",
        "\\mathbb{R}^n",
        "\\mathcal{O}(n \\log n)",
        "\\mathbf{v} \\times \\mathbf{w}",
        "\\vec{F} = m\\vec{a}",
        "\\hat{\\theta}",
        "\\overline{AB}",
        "\\underbrace{a+b}_{n}",
        "\\forall x \\in A, \\exists y",
        "A \\subseteq B \\cup C",
        "\\neg (p \\land q) \\iff \\neg p \\lor \\neg q",
        "f: X \\to Y",
        "\\partial_t u = \\Delta u",
        "\\oint_C \\mathbf{F} \\cdot d\\mathbf{r}",
        "\\iint_D f(x,y)\\,dA",
        "x \\equiv 1 \\pmod{3}",
        "\\lfloor x \\rfloor + \\lceil y \\rceil",
        "|x| \\le \\|v\\|",
        "\\text{if } x > 0",
        "\\operatorname{argmax}_x f(x)",
        "\\sin^2\\theta + \\cos^2\\theta = 1",
        "\\log_2 8 = 3",
        "10^{-3}",
        "\\infty",
        "\\pi r^2",
        "E = mc^2",
        "\\hbar \\omega",
        "\\langle \\psi | \\phi \\rangle",
        "\\det(A - \\lambda I) = 0",
        "\\mathrm{d}x",
        "\\color{red}{x}",
        "\\boxed{42}",
        "\\overset{!}{=}",
        "\\xrightarrow{f}",
    ];

    /// How long one formula takes to draw. Run with
    /// `cargo test --release -- --ignored --nocapture time_to_draw_a_formula`.
    #[test]
    #[ignore]
    fn time_to_draw_a_formula() {
        let r = renderer();
        let start = std::time::Instant::now();
        let rounds = 20;
        for _ in 0..rounds {
            for latex in SAMPLES {
                let _ = r.raster(latex, MathMode::Inline, 17.6, [0.0, 0.0, 0.0, 1.0]);
            }
        }
        let each = start.elapsed() / (rounds * SAMPLES.len()) as u32;
        println!("one formula drawn in {each:?} on average");
    }

    #[test]
    fn lone_display_formula_needs_the_whole_line() {
        assert_eq!(lone_display_formula("$$x^2$$"), Some("x^2"));
        assert_eq!(
            lone_display_formula("  $$ \\sum_i a_i $$  "),
            Some(" \\sum_i a_i ")
        );
        assert_eq!(lone_display_formula("$$$$"), None);
        assert_eq!(lone_display_formula("$$ $$"), None);
        assert_eq!(lone_display_formula("see $$x$$"), None);
        assert_eq!(lone_display_formula("$$a$$ and $$b$$"), None);
        assert_eq!(lone_display_formula("$$a\\$$"), None);
        assert_eq!(lone_display_formula(r"$$a\\$$"), Some(r"a\\"));
        assert_eq!(lone_display_formula("$x$"), None);
    }

    #[test]
    fn split_formula_reads_both_forms() {
        assert_eq!(split_formula("$x$"), Some(("x", MathMode::Inline)));
        assert_eq!(split_formula("$$x$$"), Some(("x", MathMode::Display)));
        assert_eq!(split_formula("x"), None);
    }

    #[test]
    fn every_sample_renders_as_pixels_and_svg() {
        let r = renderer();
        for latex in SAMPLES {
            for mode in [MathMode::Inline, MathMode::Display] {
                let raster = r
                    .raster(latex, mode, 20.0, [0.1, 0.1, 0.1, 1.0])
                    .unwrap_or_else(|e| panic!("{latex}: {e}"));
                assert!(raster.width > 0 && raster.height > 0, "{latex}");
                assert_eq!(
                    raster.rgba.len(),
                    (raster.width * raster.height * 4) as usize
                );
                assert!(raster.baseline <= raster.height, "{latex}");
                assert!(
                    raster.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0),
                    "{latex}: nothing drawn"
                );
                let svg = r
                    .svg(latex, mode)
                    .unwrap_or_else(|e| panic!("{latex}: {e}"));
                assert!(svg.svg.starts_with("<svg"), "{latex}");
                assert!(svg.width_em > 0.0);
            }
        }
    }

    #[test]
    fn broken_formulas_are_errors_not_crashes() {
        let r = renderer();
        for latex in [
            "",
            "   ",
            "\\frac{",
            "\\frac{a}",
            "x^",
            "}",
            "\\begin{pmatrix}",
            "\\left(",
            "\\notacommand",
            "{{{{",
        ] {
            assert!(
                r.raster(latex, MathMode::Inline, 20.0, [0.0, 0.0, 0.0, 1.0])
                    .is_err(),
                "{latex:?} should not render"
            );
        }
        let long = "x+".repeat(MAX_FORMULA_BYTES);
        assert!(r.svg(&long, MathMode::Inline).is_err());
    }

    /// A long thin formula must never make a picture wider or taller than
    /// a GPU texture may be: it is drawn smaller, or it is an error.
    #[test]
    fn huge_formulas_stay_within_the_picture_limit() {
        let r = renderer();
        let long_sum = "a+".repeat(MAX_FORMULA_BYTES / 2 - 1) + "a";
        assert!(long_sum.len() <= MAX_FORMULA_BYTES);
        for latex in [
            "\\rule{500em}{1pt}",
            "\\rule{1pt}{500em}",
            "\\rule{300em}{300em}",
            "\\rule{12em}{1pt}",
            long_sum.as_str(),
        ] {
            for px_per_em in [12.0, 17.6, 35.2, 70.4, 400.0] {
                for mode in [MathMode::Inline, MathMode::Display] {
                    if let Ok(raster) = r.raster(latex, mode, px_per_em, [0.0, 0.0, 0.0, 1.0]) {
                        assert!(
                            raster.width <= MAX_RASTER_SIDE && raster.height <= MAX_RASTER_SIDE,
                            "{latex} at {px_per_em}: {}x{}",
                            raster.width,
                            raster.height
                        );
                        assert!(
                            u64::from(raster.width) * u64::from(raster.height) <= MAX_RASTER_PIXELS,
                            "{latex} at {px_per_em}: {}x{} has too many pixels",
                            raster.width,
                            raster.height
                        );
                        assert_eq!(
                            raster.rgba.len(),
                            (raster.width * raster.height * 4) as usize
                        );
                    }
                }
            }
        }
        // Just too long at a large size: drawn smaller, not refused.
        let fitted = r
            .raster("\\rule{500em}{1pt}", MathMode::Inline, 17.6, [0.0; 4])
            .expect("shrunk to fit");
        assert!(fitted.width <= MAX_RASTER_SIDE && fitted.width > MAX_RASTER_SIDE / 2);
        // Far too long: refused, so the editor shows the source.
        assert!(r
            .raster("\\rule{500em}{1pt}", MathMode::Inline, 70.4, [0.0; 4])
            .is_err());
    }

    #[test]
    fn fit_font_size_keeps_small_formulas_and_caps_big_ones() {
        assert_eq!(fit_font_size(20.0, 10.0, 2.0), Ok(20.0));
        let fitted = fit_font_size(20.0, 600.0, 1.0).unwrap();
        assert!(fitted < 20.0 && 600.0 * fitted < MAX_RASTER_SIDE as f32);
        assert!(fit_font_size(20.0, 2000.0, 1.0).is_err());
        assert!(fit_font_size(20.0, 1.0, 2000.0).is_err());
        assert!(fit_font_size(20.0, f32::INFINITY, 1.0).is_err());
        // Square: 300em x 300em at 27 px/em fits the side limit (8100 px)
        // but is 65.6 M pixels, so it is drawn at about half size.
        let fitted = fit_font_size(27.0, 300.0, 300.0).unwrap();
        assert!(fitted < 27.0);
        let side = 300.0 * fitted + 2.0;
        assert!(side * side <= MAX_RASTER_PIXELS as f32);
        // Bigger still: it would have to shrink past half size, so refused.
        assert!(fit_font_size(35.2, 300.0, 300.0).is_err());
    }

    /// Random edits of the samples (a fixed seed, so a failure repeats):
    /// dropped, doubled and swapped characters, and stray braces.
    #[test]
    fn mangled_samples_are_safe() {
        let r = renderer();
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n.max(1) as u64) as usize
        };
        let extras = ['{', '}', '\\', '^', '_', '&', '$', '#', '%', '~', ' ', 'x'];
        for round in 0..1500 {
            let mut chars: Vec<char> = SAMPLES[round % SAMPLES.len()].chars().collect();
            for _ in 0..1 + next(4) {
                let at = next(chars.len() + 1);
                match next(4) {
                    0 if at < chars.len() => {
                        chars.remove(at);
                    }
                    1 if at < chars.len() => {
                        let c = chars[at];
                        chars.insert(at, c);
                    }
                    2 if at + 1 < chars.len() => chars.swap(at, at + 1),
                    _ => chars.insert(at, extras[next(extras.len())]),
                }
            }
            let latex: String = chars.into_iter().collect();
            let _ = r.raster(&latex, MathMode::Inline, 10.0, [0.0, 0.0, 0.0, 1.0]);
            let _ = r.svg(&latex, MathMode::Display);
        }
    }

    /// Typing a formula shows every prefix of it, so none may crash the
    /// app (release builds abort on panic).
    #[test]
    fn every_prefix_of_every_sample_is_safe() {
        let r = renderer();
        for latex in SAMPLES {
            for (end, _) in latex.char_indices().skip(1) {
                let _ = r.raster(&latex[..end], MathMode::Inline, 12.0, [0.0, 0.0, 0.0, 1.0]);
                let _ = r.raster(&latex[end..], MathMode::Display, 12.0, [0.0, 0.0, 0.0, 1.0]);
            }
        }
    }
}
