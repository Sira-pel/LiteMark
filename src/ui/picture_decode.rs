//! Decoding the pictures shown in notes, off the UI thread.
//!
//! A note can point at any file, and a few hundred bytes of SVG or GIF can ask
//! for gigabytes of pixels. Release builds abort when an allocation fails, so
//! every format is drawn within the limits below: too much is drawn smaller,
//! and what can't be read is an error the editor shows in its place. That
//! covers errors the decoders return. A panic in one ends a release build,
//! like any other panic.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::{Arc, LazyLock};

use gpui::{ImageCacheError, RenderImage};
use image::codecs::{gif::GifDecoder, webp::WebPDecoder};
use image::error::{DecodingError, ImageError};
use image::{
    AnimationDecoder, Frame, Frames, ImageDecoder, ImageFormat, ImageReader, ImageResult, Limits,
    RgbaImage,
};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg;

/// Longest side of a decoded GIF, WebP or other bitmap.
pub const MAX_RASTER_DIM: u32 = 2048;
/// Longest side of a drawn SVG.
const MAX_SVG_DIM: f32 = 4096.0;
/// SVGs are drawn at twice their size, so they stay sharp when enlarged.
const SVG_SCALE: f32 = 2.0;
/// Largest SVG file that is parsed.
const MAX_SVG_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// An animation with so many frames that each would be smaller than this
/// (about 340x190) is shown as a still.
const MIN_FRAME_BYTES: u64 = 256 * 1024;
/// Memory a kept frame takes besides its pixels (about 90 bytes). A GIF of a
/// few MB can hold a million frames of one pixel.
const FRAME_OVERHEAD_BYTES: u64 = 128;
/// Pixels one frame of an animation may have in the file. The decoder holds
/// three of them at a time.
const MAX_SOURCE_FRAME_BYTES: u64 = 128 * 1024 * 1024;
/// Pixels decoded for one animation before giving up on playing it.
const MAX_ANIMATION_WORK_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// Decode the picture at `path`. Bitmaps are shrunk to fit `max_dim`. All
/// frames of an animation, or everything an SVG needs while it is drawn, take
/// at most `max_bytes`.
pub fn decode_picture(
    path: &Path,
    max_dim: u32,
    max_bytes: u64,
) -> Result<Arc<RenderImage>, ImageCacheError> {
    let reader = ImageReader::open(path)?.with_guessed_format()?;
    // `image` knows every format the editor shows but SVG.
    let Some(format) = reader.format() else {
        return decode_svg(path, max_bytes);
    };
    let frames = match decode_animation(path, format, max_dim, max_bytes)? {
        Some(frames) => frames,
        None => {
            // The reader refuses pictures over 512 MB of pixels by itself.
            let picture = reader.decode()?.into_rgba8();
            let size = fit_within(picture.dimensions(), max_dim);
            vec![Frame::new(to_bgra(picture, size))]
        }
    };
    Ok(Arc::new(RenderImage::new(frames)))
}

fn rgba_bytes((w, h): (u32, u32)) -> u64 {
    u64::from(w) * u64::from(h) * 4
}

/// `size` shrunk, never enlarged, so neither side is over `max_dim`.
fn fit_within(size: (u32, u32), max_dim: u32) -> (u32, u32) {
    let longest = size.0.max(size.1);
    if longest <= max_dim {
        return size;
    }
    scale_size(size, f64::from(max_dim) / f64::from(longest))
}

fn scale_size((w, h): (u32, u32), scale: f64) -> (u32, u32) {
    let side = |v: u32| ((f64::from(v) * scale).round() as u32).max(1);
    (side(w), side(h))
}

/// Resize to `size` and swap to the BGRA order GPUI draws.
fn to_bgra(mut picture: RgbaImage, size: (u32, u32)) -> RgbaImage {
    if picture.dimensions() != size {
        let filter = image::imageops::FilterType::Triangle;
        picture = image::imageops::resize(&picture, size.0, size.1, filter);
    }
    for pixel in picture.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    picture
}

/// Every frame of a GIF or animated WebP, all shrunk alike when they would
/// take too much memory. Only the first when there are too many to play.
/// `None` for a still, or frames too large to decode one after another.
fn decode_animation(
    path: &Path,
    format: ImageFormat,
    max_dim: u32,
    max_bytes: u64,
) -> ImageResult<Option<Vec<Frame>>> {
    let Some((source, frames)) = open_animation(path, format)? else {
        return Ok(None);
    };
    let full = fit_within(source, max_dim);
    // Always the first frame, for a still.
    let frame_bytes = rgba_bytes(full) + FRAME_OVERHEAD_BYTES;
    let room = (max_bytes / frame_bytes).max(1);
    let playable = (max_bytes / frame_bytes.min(MIN_FRAME_BYTES))
        .min(MAX_ANIMATION_WORK_BYTES / rgba_bytes(source))
        .max(1);

    // The number of frames is only known at the end. Past `room` they are
    // counted but not kept, then decoded again at the size that fits.
    let mut kept = Vec::new();
    let mut count = 0u64;
    for frame in frames {
        let frame = frame?;
        count += 1;
        if count > playable {
            kept.truncate(1);
            return Ok(Some(kept));
        }
        if count <= room {
            kept.push(resize_frame(frame, full));
        } else {
            kept.truncate(1);
        }
    }
    if count == 0 {
        // A GIF may hold only a comment.
        let none = DecodingError::new(format.into(), "the picture is empty");
        return Err(ImageError::Decoding(none));
    }
    if count <= room {
        return Ok(Some(kept));
    }
    let need = count * rgba_bytes(full);
    let size = scale_size(full, (max_bytes as f64 / need as f64).sqrt());
    let Some((_, frames)) = open_animation(path, format)? else {
        return Ok(None);
    };
    frames
        .take(count as usize)
        .map(|frame| Ok(resize_frame(frame?, size)))
        .collect::<ImageResult<_>>()
        .map(Some)
}

fn resize_frame(frame: Frame, size: (u32, u32)) -> Frame {
    let delay = frame.delay();
    Frame::from_parts(to_bgra(frame.into_buffer(), size), 0, 0, delay)
}

/// The size and the frames of a GIF or an animated WebP.
fn open_animation(
    path: &Path,
    format: ImageFormat,
) -> ImageResult<Option<((u32, u32), Frames<'static>)>> {
    if !matches!(format, ImageFormat::Gif | ImageFormat::WebP) {
        return Ok(None);
    }
    let file = BufReader::new(File::open(path)?);
    let (size, frames) = if format == ImageFormat::Gif {
        let mut gif = GifDecoder::new(file)?;
        gif.set_limits(Limits::default())?;
        (gif.dimensions(), gif.into_frames())
    } else {
        let mut webp = WebPDecoder::new(file)?;
        if !webp.has_animation() {
            return Ok(None);
        }
        webp.set_background_color(image::Rgba([0, 0, 0, 0]))?;
        (webp.dimensions(), webp.into_frames())
    };
    let bytes = rgba_bytes(size);
    Ok((bytes > 0 && bytes <= MAX_SOURCE_FRAME_BYTES).then_some((size, frames)))
}

fn decode_svg(path: &Path, max_bytes: u64) -> Result<Arc<RenderImage>, ImageCacheError> {
    let mut text = String::new();
    let read = File::open(path)?
        .take(MAX_SVG_FILE_BYTES + 1)
        .read_to_string(&mut text)?;
    if read as u64 > MAX_SVG_FILE_BYTES {
        return Err(ImageCacheError::Asset("the SVG file is too large".into()));
    }
    // Deeply nested groups need more stack than a pool thread has.
    let picture = std::thread::Builder::new()
        .name("litemark-svg".into())
        .stack_size(32 * 1024 * 1024)
        .spawn(move || draw_svg(&text, max_bytes))?
        .join()
        // Only in debug builds: a panic ends a release build.
        .map_err(|_| ImageCacheError::Asset("the SVG could not be drawn".into()))??;
    Ok(Arc::new(RenderImage::new(vec![Frame::new(picture)])))
}

/// Draw an SVG, as BGRA pixels.
fn draw_svg(text: &str, max_bytes: u64) -> Result<RgbaImage, ImageCacheError> {
    let too_large = || ImageCacheError::Asset("the SVG needs too much memory".into());
    let tree = usvg::Tree::from_str(text, &SVG_OPTIONS)
        .map_err(|err| ImageCacheError::Asset(err.to_string().into()))?;
    let scale = svg_scale(&tree, max_bytes).ok_or_else(too_large)?;
    let side = |v: f32| ((v * scale) as u32).max(1);
    let (w, h) = (side(tree.size().width()), side(tree.size().height()));
    let mut pixmap = Pixmap::new(w, h).ok_or_else(too_large)?;
    let transform = Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let mut pixels = pixmap.take();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        // To BGRA, and undo the premultiplied alpha.
        pixel.swap(0, 2);
        let alpha = f32::from(pixel[3]) / 255.0;
        if alpha > 0.0 {
            for channel in &mut pixel[..3] {
                *channel = (f32::from(*channel) / alpha) as u8;
            }
        }
    }
    RgbaImage::from_raw(w, h, pixels).ok_or_else(too_large)
}

/// SVG settings: system fonts, loaded once a picture has text, and no files
/// other than the picture itself. A path in it could name a network share,
/// and reading one makes Windows send the user's credentials.
static SVG_OPTIONS: LazyLock<usvg::Options<'static>> = LazyLock::new(|| {
    static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        Arc::new(fonts)
    });
    let select_font = usvg::FontResolver::default_font_selector();
    let embedded = usvg::ImageHrefResolver::default_data_resolver();
    usvg::Options {
        font_resolver: usvg::FontResolver {
            select_font: Box::new(move |font, fonts| {
                if fonts.is_empty() {
                    *fonts = FONTS.clone();
                }
                select_font(font, fonts)
            }),
            select_fallback: usvg::FontResolver::default_fallback_selector(),
        },
        image_href_resolver: usvg::ImageHrefResolver {
            // Compressed data can unpack to any size.
            resolve_data: Box::new(move |mime, data, options| {
                let gzip = data.starts_with(&[0x1f, 0x8b]);
                (!gzip).then(|| embedded(mime, data, options)).flatten()
            }),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    }
});

/// Twice the SVG's size, or smaller where that breaks a limit. `None` if it
/// needs too much memory at any size.
fn svg_scale(tree: &usvg::Tree, max_bytes: u64) -> Option<f32> {
    let longest = tree.size().width().max(tree.size().height());
    let mut scale = SVG_SCALE.min(MAX_SVG_DIM / longest);
    // Memory grows about with the square of the scale. Not exactly, since sizes
    // are rounded up to whole pixels, so a small picture can take a few tries.
    for _ in 0..20 {
        let need = svg_bytes(tree, scale);
        if need <= max_bytes as f64 {
            return Some(scale);
        }
        scale *= 0.99 * (max_bytes as f64 / need).sqrt() as f32;
    }
    None
}

/// Bytes `resvg` holds at once while it draws `tree` at `scale`, never less
/// than it really needs. It draws groups with opacity, clips, masks or filters
/// on a layer of their own and a pattern on a tile of its full size, and none
/// of those has to fit in the picture.
fn svg_bytes(tree: &usvg::Tree, scale: f32) -> f64 {
    let side = |v: f32| f64::from(v * scale).max(1.0);
    let size = (side(tree.size().width()), side(tree.size().height()));
    let canvas = Canvas::new(Transform::from_scale(scale, scale), size);
    4.0 * (canvas.pixels() + canvas.inside(tree.root()))
}

/// What a part of an SVG is drawn on. Sizes are width and height in pixels.
#[derive(Clone, Copy)]
struct Canvas {
    transform: Transform,
    size: (f64, f64),
    /// Layers are cut off at this size.
    largest_layer: (f64, f64),
    /// A clip draws its layers at the full size of what it clips.
    full_size_layers: bool,
}

impl Canvas {
    /// The canvas of a whole SVG: its layers can be five times as wide and high.
    fn new(transform: Transform, size: (f64, f64)) -> Self {
        Self {
            transform,
            size,
            largest_layer: (size.0 * 5.0, size.1 * 5.0),
            full_size_layers: false,
        }
    }

    fn pixels(self) -> f64 {
        self.size.0 * self.size.1
    }

    /// Pixels held on top of this canvas while the children of `group` are
    /// drawn. One is finished before the next starts, so the largest counts.
    fn inside(self, group: &usvg::Group) -> f64 {
        let children = group.children().iter();
        children.map(|node| self.node(node)).fold(0.0, f64::max)
    }

    fn node(self, node: &usvg::Node) -> f64 {
        match node {
            usvg::Node::Group(group) => self.group(group),
            usvg::Node::Path(path) => {
                let fill = path.fill().map(|fill| fill.paint());
                let stroke = path.stroke().map(|stroke| stroke.paint());
                let paints = fill.into_iter().chain(stroke);
                paints.map(|paint| self.paint(paint)).fold(0.0, f64::max)
            }
            // Another SVG inside this one is drawn as a picture of its own.
            usvg::Node::Image(image) => match image.kind() {
                usvg::ImageKind::SVG(tree) => {
                    self.pixels() + Self::new(self.transform, self.size).inside(tree.root())
                }
                _ => 0.0,
            },
            usvg::Node::Text(text) => self.inside(text.flattened()),
        }
    }

    fn paint(self, paint: &usvg::Paint) -> f64 {
        let usvg::Paint::Pattern(pattern) = paint else {
            return 0.0;
        };
        let (sx, sy) = self.transform.pre_concat(pattern.transform()).get_scale();
        let rect = pattern.rect();
        // A tile is whole pixels, and its content is stretched to fill it.
        let (width, height) = ((rect.width() * sx).round(), (rect.height() * sy).round());
        let tile = Self {
            transform: Transform::from_scale(width / rect.width(), height / rect.height()),
            size: (width.into(), height.into()),
            ..self
        };
        tile.pixels() + tile.inside(pattern.root())
    }

    fn group(mut self, group: &usvg::Group) -> f64 {
        self.transform = self.transform.pre_concat(group.transform());
        if !group.should_isolate() {
            return self.inside(group);
        }
        if !group.filters().is_empty() && !self.straighten() {
            return 0.0;
        }
        let mut layer = self;
        if !self.full_size_layers {
            // With a border of two pixels on every side.
            let bounds = group.layer_bounding_box();
            let bounds = bounds.and_then(|bounds| bounds.transform(self.transform));
            layer.size = bounds.map_or((0.0, 0.0), |bounds| {
                let (width, height) = self.largest_layer;
                (
                    (f64::from(bounds.width()) + 4.0).min(width),
                    (f64::from(bounds.height()) + 4.0).min(height),
                )
            });
        }
        // Held with the layer: its content while that is drawn, then a picture
        // and a mask for every clip and mask in turn, with their own content.
        let mut held = layer.inside(group);
        let mut copies = 0.0;
        for clip in std::iter::successors(group.clip_path(), |clip| clip.clip_path()) {
            copies += 2.0 * layer.pixels();
            let clip_canvas = Self {
                full_size_layers: true,
                ..layer
            };
            held = held.max(copies + clip_canvas.inside(clip.root()));
        }
        for mask in std::iter::successors(group.mask(), |mask| mask.mask()) {
            copies += 2.0 * layer.pixels();
            held = held.max(copies + layer.inside(mask.root()));
        }
        for filter in group.filters() {
            held = held.max(layer.filter(filter));
        }
        layer.pixels() + held
    }

    /// Filters work on an upright layer that is turned or skewed when it is
    /// done, so the cut-off is turned the other way and can grow. False when
    /// the group is squashed flat, which draws nothing.
    fn straighten(&mut self) -> bool {
        let t = self.transform;
        let (sx, sy) = (t.sx.hypot(t.ky), t.kx.hypot(t.sy));
        let turn = Transform::from_row(t.sx / sx, t.ky / sx, t.kx / sy, t.sy / sy, 0.0, 0.0);
        let Some(back) = turn.invert() else {
            return false;
        };
        let (width, height) = self.largest_layer;
        let side = |a: f32, b: f32| f64::from(a.abs()) * width + f64::from(b.abs()) * height + 2.0;
        self.largest_layer = (side(back.sx, back.kx), side(back.ky, back.sy));
        self.transform = Transform::from_scale(sx, sy);
        true
    }

    /// Pixels a filter on this layer holds: the result of every step, a copy of
    /// the layer and up to three more for the step it is at.
    fn filter(self, filter: &usvg::filter::Filter) -> f64 {
        let canvas = Self {
            largest_layer: self.size,
            full_size_layers: false,
            ..self
        };
        let pictures = filter.primitives().iter().map(|step| match step.kind() {
            usvg::filter::Kind::Image(image) => canvas.inside(image.root()),
            _ => 0.0,
        });
        let steps = filter.primitives().len() as f64;
        self.pixels() * (steps + 4.0) + pictures.fold(0.0, f64::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{codecs::gif::GifEncoder, Delay, Rgba};
    use std::path::PathBuf;
    use std::time::Duration;

    /// A file in a folder of its own, deleted when dropped.
    const MAX_BYTES: u64 = 256 * 1024 * 1024;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str, bytes: &[u8]) -> Self {
            let dir =
                std::env::temp_dir().join(format!("litemark-decode-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            Self(path)
        }

        fn gif(name: &str, (w, h): (u32, u32), frames: u32) -> Self {
            let mut bytes = Vec::new();
            let mut encoder = GifEncoder::new_with_speed(&mut bytes, 30);
            for i in 0..frames {
                let picture = RgbaImage::from_pixel(w, h, Rgba([255, 10 * i as u8, 0, 255]));
                let delay = Delay::from_numer_denom_ms(50 + 10 * i, 1);
                let frame = Frame::from_parts(picture, 0, 0, delay);
                encoder.encode_frame(frame).unwrap();
            }
            drop(encoder);
            Self::new(name, &bytes)
        }

        fn decode(&self) -> Arc<RenderImage> {
            decode_picture(&self.0, MAX_RASTER_DIM, MAX_BYTES).expect("decode")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    fn dimensions(picture: &RenderImage) -> (i32, i32) {
        let size = picture.size(0);
        (size.width.0, size.height.0)
    }

    fn svg(width: u32, height: u32, body: &str) -> String {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}">{body}</svg>"#
        )
    }

    #[test]
    fn a_gif_without_a_picture_is_an_error() {
        let gif = Fixture::new("empty.gif", b"GIF89a\x01\0\x01\0\0\0\0\x21\xfe\x01a\0;");
        assert!(decode_picture(&gif.0, MAX_RASTER_DIM, MAX_BYTES).is_err());
    }

    #[test]
    fn frames_of_one_pixel_count_with_what_they_take_besides_it() {
        let gif = Fixture::gif("dots.gif", (1, 1), 25);
        let frames = |max_bytes| {
            let picture = decode_picture(&gif.0, MAX_RASTER_DIM, max_bytes).unwrap();
            picture.frame_count()
        };
        assert_eq!(frames(25 * (4 + FRAME_OVERHEAD_BYTES)), 25);
        // Their pixels alone would fit: too many to play, so a still.
        assert_eq!(frames(1000), 1);
    }

    #[test]
    fn a_large_bitmap_is_shrunk_and_stored_as_bgra() {
        let mut bytes = std::io::Cursor::new(Vec::new());
        RgbaImage::from_pixel(400, 200, Rgba([255, 10, 20, 255]))
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        let png = Fixture::new("big.png", bytes.get_ref());
        let picture = decode_picture(&png.0, 100, MAX_BYTES).expect("decode");
        assert_eq!(dimensions(&picture), (100, 50));
        assert_eq!(picture.as_bytes(0).unwrap()[..4], [20, 10, 255, 255]);
    }

    #[test]
    fn an_ordinary_svg_is_drawn_at_twice_its_size() {
        let body = r##"<rect width="100" height="50" fill="#ff0a14"/>"##;
        let file = Fixture::new("small.svg", svg(100, 50, body).as_bytes());
        let picture = file.decode();
        assert_eq!(dimensions(&picture), (200, 100));
        assert_eq!(picture.as_bytes(0).unwrap()[..4], [20, 10, 255, 255]);
    }

    #[test]
    fn a_huge_svg_is_drawn_smaller() {
        let body = r#"<rect width="120000" height="60000" fill="red"/>"#;
        let picture = draw_svg(&svg(120_000, 60_000, body), MAX_BYTES).unwrap();
        assert_eq!(picture.dimensions(), (4096, 2048));
        assert_eq!(picture.get_pixel(4095, 2047).0, [0, 0, 255, 255]);
    }

    #[test]
    fn a_small_svg_with_a_huge_pattern_is_drawn_smaller() {
        let body = r#"<pattern id="p" width="120000" height="120000"
            patternUnits="userSpaceOnUse"><rect width="9" height="9"/></pattern>
            <rect width="100" height="100" fill="url(#p)"/>"#;
        let picture = draw_svg(&svg(100, 100, body), MAX_BYTES).unwrap();
        assert!(picture.width() < 100);
    }

    #[test]
    fn an_svg_is_scaled_to_the_memory_its_layers_need() {
        let scale = |body: &str| {
            let tree = usvg::Tree::from_str(&svg(1000, 1000, body), &SVG_OPTIONS).unwrap();
            let scale = svg_scale(&tree, MAX_BYTES).unwrap();
            assert!(svg_bytes(&tree, scale) <= MAX_BYTES as f64);
            scale
        };
        // Drawn far outside the picture too, so its layer is 25 times as large.
        let wide = r#"<rect x="-9999" y="-9999" width="99999" height="99999"/>"#;
        let inside = r#"<rect width="1000" height="1000"/>"#;
        let nested = |attrs: &str, n: usize, shape: &str| {
            let open = format!("<g {attrs}>").repeat(n);
            format!("{open}{shape}{}", "</g>".repeat(n))
        };
        assert_eq!(scale(inside), SVG_SCALE);
        assert_eq!(scale(&nested(r#"opacity=".9""#, 4, inside)), SVG_SCALE);
        assert!(scale(&nested(r#"opacity=".9""#, 1, wide)) < SVG_SCALE);
        assert!(scale(&nested(r#"opacity=".9""#, 20, wide)) < 0.5);

        // Each of these is itself clipped or masked by the one before it.
        for (tag, attr) in [("clipPath", "clip-path"), ("mask", "mask")] {
            let chain: String = (1..=30)
                .map(|i| {
                    let before = format!("url(#m{})", i - 1);
                    format!(r##"<{tag} id="m{i}" {attr}="{before}">{inside}</{tag}>"##)
                })
                .collect();
            let shape = nested(&format!(r##"{attr}="url(#m30)""##), 1, inside);
            assert!(scale(&(chain + &shape)) < SVG_SCALE, "{tag}");
        }
        let steps = r#"<feOffset dx="1"/>"#.repeat(40);
        let filter = format!(r#"<filter id="f">{steps}</filter>"#);
        let shape = nested(r##"filter="url(#f)""##, 1, inside);
        assert!(scale(&(filter + &shape)) < SVG_SCALE);
    }

    #[test]
    fn deeply_nested_groups_do_not_overflow_the_stack() {
        let body = format!(
            r#"{}<rect width="20" height="20"/>{}"#,
            r#"<g opacity=".99">"#.repeat(1000),
            "</g>".repeat(1000)
        );
        let file = Fixture::new("deep.svg", svg(20, 20, &body).as_bytes());
        assert_eq!(dimensions(&file.decode()), (40, 40));
    }

    #[test]
    fn an_svg_shows_embedded_pictures_but_reads_no_other_file() {
        let red = svg(10, 10, r#"<rect width="10" height="10" fill="red"/>"#);
        let other = Fixture::new("other.svg", red.as_bytes());
        let image = |href: &str| {
            let body = format!(r#"<image width="10" height="10" href="{href}"/>"#);
            draw_svg(&svg(10, 10, &body), MAX_BYTES)
                .unwrap()
                .get_pixel(9, 9)
                .0
        };
        let escaped = red.replace('<', "%3C").replace('"', "%22");
        let escaped = escaped.replace('>', "%3E").replace(' ', "%20");
        assert_eq!(
            image(&format!("data:image/svg+xml,{escaped}")),
            [0, 0, 255, 255]
        );
        assert_eq!(image(&other.0.display().to_string()), [0, 0, 0, 0]);
    }

    // Reading or drawing these without end overflows the stack, which ends the
    // whole app.
    #[test]
    fn an_svg_whose_parts_refer_to_each_other_in_a_loop_is_harmless() {
        let shape = |attrs: &str| format!(r#"<rect width="9" height="9" {attrs}/>"#);
        // a uses b, b uses c and c uses a.
        let ring = |tag: &str, attr: &str| {
            let part = |id: &str, next: &str| {
                let inside = shape(&format!(r##"{attr}="url(#{next})""##));
                format!(r#"<{tag} id="{id}" width="4" height="4">{inside}</{tag}>"#)
            };
            let used = shape(&format!(r##"{attr}="url(#a)""##));
            part("a", "b") + &part("b", "c") + &part("c", "a") + &used
        };
        let plain = shape("");
        // A pattern takes on the fill of the group it is written in.
        let in_its_own_group = format!(
            r##"<g fill="url(#p)"><pattern id="p" width="4" height="4"
                patternUnits="userSpaceOnUse">{plain}</pattern>{plain}</g>"##
        );
        let styled = format!(
            r##"<style>.x {{ mask: url(#b) }} mask > .y {{ mask: url(#a) }}</style>
                <mask id="a">{}</mask><mask id="b">{}</mask>{}"##,
            shape(r#"class="x""#),
            shape(r#"class="y""#),
            shape(r##"mask="url(#a)""##),
        );
        let filters = format!(
            r##"<filter id="a"><feImage href="#x"/></filter>
                <filter id="b"><feImage href="#y"/></filter>{}{}"##,
            shape(r##"id="x" filter="url(#b)""##),
            shape(r##"id="y" filter="url(#a)""##),
        );
        for body in [
            ring("mask", "mask"),
            ring("clipPath", "clip-path"),
            ring("pattern", "fill"),
            in_its_own_group,
            styled,
            filters,
        ] {
            assert_eq!(
                draw_svg(&svg(20, 20, &body), MAX_BYTES).unwrap().width(),
                40
            );
        }
    }

    #[test]
    fn a_filter_on_a_turned_group_counts_its_whole_layer() {
        // Upright, the layer is larger than the picture it is cut off at.
        let bytes = |transform: &str| {
            let body = format!(
                r##"<filter id="f"><feOffset dx="1"/></filter><g filter="url(#f)"
                    transform="{transform}"><rect x="-9999" y="-9999" width="99999" height="99999"/></g>"##
            );
            let tree = usvg::Tree::from_str(&svg(100, 100, &body), &SVG_OPTIONS).unwrap();
            svg_bytes(&tree, 1.0)
        };
        assert!(bytes("rotate(45)") > 1.9 * bytes("rotate(0)"));
    }

    #[test]
    fn a_broken_svg_is_an_error() {
        let file = Fixture::new("broken.svg", b"<svg width=\"10\" height=\"10\">");
        assert!(decode_picture(&file.0, MAX_RASTER_DIM, MAX_BYTES).is_err());
    }

    #[test]
    fn an_ordinary_animation_keeps_its_size_frames_and_timing() {
        let gif = Fixture::gif("small.gif", (32, 16), 3);
        let picture = gif.decode();
        assert_eq!(picture.frame_count(), 3);
        assert_eq!(dimensions(&picture), (32, 16));
        let delay = |i| Duration::from(picture.delay(i)).as_millis();
        assert_eq!((delay(0), delay(1), delay(2)), (50, 60, 70));
        // Red stored as BGRA.
        assert_eq!(picture.as_bytes(0).unwrap()[..4], [0, 0, 255, 255]);
    }

    #[test]
    fn an_animated_webp_keeps_its_frames_and_timing() {
        // 8x4, a red frame for 70 ms and a blue one for 120 ms.
        const WEBP: &[u8] =
            b"\x52\x49\x46\x46\x84\x00\x00\x00\x57\x45\x42\x50\x56\x50\x38\x58\x0a\x00\x00\x00\x02\
          \x00\x00\x00\x07\x00\x00\x03\x00\x00\x41\x4e\x49\x4d\x06\x00\x00\x00\x00\x00\x00\x00\
          \x00\x00\x41\x4e\x4d\x46\x28\x00\x00\x00\x00\x00\x00\x00\x00\x00\x07\x00\x00\x03\x00\
          \x00\x46\x00\x00\x02\x56\x50\x38\x4c\x0f\x00\x00\x00\x2f\x07\xc0\x00\x00\x07\x10\xfd\
          \x8f\xfe\x07\x22\xa2\xff\x01\x00\x41\x4e\x4d\x46\x28\x00\x00\x00\x00\x00\x00\x00\x00\
          \x00\x07\x00\x00\x03\x00\x00\x78\x00\x00\x00\x56\x50\x38\x4c\x0f\x00\x00\x00\x2f\x07\
          \xc0\x00\x00\x07\x10\xd1\xff\xfe\x07\x22\xa2\xff\x01\x00";
        let picture = Fixture::new("anim.webp", WEBP).decode();
        assert_eq!(picture.frame_count(), 2);
        assert_eq!(dimensions(&picture), (8, 4));
        assert_eq!(Duration::from(picture.delay(1)).as_millis(), 120);
        assert_eq!(picture.as_bytes(0).unwrap()[..4], [0, 0, 255, 255]);
        let blue = &picture.as_bytes(1).unwrap()[..4];
        assert!(blue[0] > 250 && blue[1..] == [0, 0, 255], "{blue:?}");
    }

    #[test]
    fn an_animation_over_the_limit_is_shrunk_then_shown_as_a_still() {
        const FRAME: u64 = 512 * 256 * 4;
        let gif = Fixture::gif("long.gif", (512, 256), 4);
        let decode = |max_bytes| {
            decode_animation(&gif.0, ImageFormat::Gif, MAX_RASTER_DIM, max_bytes)
                .unwrap()
                .unwrap()
        };
        assert_eq!(decode(4 * FRAME).len(), 4);

        // Room for two whole frames: all four are kept at half the area.
        let shrunk = decode(2 * FRAME);
        assert_eq!(shrunk.len(), 4);
        for frame in &shrunk {
            assert_eq!(frame.buffer().dimensions(), (362, 181));
        }
        assert_eq!(Duration::from(shrunk[3].delay()).as_millis(), 80);

        // Four frames would each be too small to be worth playing.
        let still = decode(FRAME);
        assert_eq!(still.len(), 1);
        assert_eq!(still[0].buffer().dimensions(), (512, 256));
        // Even with no room at all there is a still.
        assert_eq!(decode(0).len(), 1);
    }

    #[test]
    fn an_animation_with_enormous_frames_is_not_played() {
        // The header claims 65535x65535 pixels.
        let gif = Fixture::gif("bomb.gif", (8, 8), 2);
        let mut bytes = std::fs::read(&gif.0).unwrap();
        bytes[6..10].fill(0xff);
        std::fs::write(&gif.0, bytes).unwrap();
        let animation = decode_animation(&gif.0, ImageFormat::Gif, 2048, MAX_BYTES);
        assert!(animation.unwrap().is_none());
        assert!(decode_picture(&gif.0, MAX_RASTER_DIM, MAX_BYTES).is_err());
    }
}
