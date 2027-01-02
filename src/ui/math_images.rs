//! Formulas drawn for the editor. Each one is drawn once on a background
//! thread, never while a key is being handled, and kept for the frames that
//! show it again. Until it is ready the editor shows the formula's source.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{px, size, App, AppContext, Context, Entity, Pixels, RenderImage, Size, Window};

use crate::fxhash::FxHashMap;
use crate::markdown::math::{renderer, MathMode, MAX_RASTER_SIDE};

/// Formulas kept once they leave the screen. A note rarely shows more than a
/// few dozen at once; each kept formula is a small texture.
const KEEP_OFF_SCREEN: usize = 128;

/// Pixel bytes kept for formulas off the screen. Each drawn formula holds
/// one copy of its pixels (in its [`RenderImage`], which GPUI needs to upload
/// it again) and one in the GPU atlas, so this is about half of what they
/// cost in all. Formulas on screen are kept whatever their size.
const KEEP_OFF_SCREEN_BYTES: usize = 64 * 1024 * 1024;

/// One formula at one size and color.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MathKey {
    pub latex: Arc<str>,
    pub mode: MathMode,
    /// Device pixels per em, in sixteenths.
    pub px_per_em_16: u32,
    pub color: [u8; 4],
}

impl MathKey {
    pub fn new(latex: &str, mode: MathMode, px_per_em: f32, color: gpui::Hsla) -> Self {
        Self {
            latex: Arc::from(latex),
            mode,
            px_per_em_16: (px_per_em * 16.0).round().max(1.0) as u32,
            color: color_bytes(color),
        }
    }
}

fn color_bytes(color: gpui::Hsla) -> [u8; 4] {
    let rgba = gpui::Rgba::from(color);
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [byte(rgba.r), byte(rgba.g), byte(rgba.b), byte(rgba.a)]
}

/// A drawn formula in logical pixels.
#[derive(Clone)]
pub struct MathImage {
    pub image: Arc<RenderImage>,
    pub size: Size<Pixels>,
    /// From the top edge down to the baseline.
    pub baseline: Pixels,
}

#[derive(Clone)]
pub enum MathState {
    /// Being drawn; show the source meanwhile.
    Pending,
    Ready(MathImage),
    /// RaTeX could not read it; show the source, marked.
    Failed,
}

struct Entry {
    state: MathState,
    last_frame: u64,
    /// The tab that showed it last.
    tab: Rc<str>,
    /// The window scale it was asked for at, in 1/1024.
    scale: u32,
    request_id: u64,
}

impl Entry {
    fn bytes(&self) -> usize {
        match &self.state {
            MathState::Ready(img) => image_bytes(&img.image),
            _ => 0,
        }
    }

    fn shown(&mut self, frame: u64, tab: &Rc<str>) {
        self.last_frame = frame;
        if self.tab != *tab {
            self.tab = tab.clone();
        }
    }
}

fn image_bytes(image: &RenderImage) -> usize {
    let s = image.size(0);
    (s.width.0.max(0) as usize) * (s.height.0.max(0) as usize) * 4
}

fn scale_key(scale: f32) -> u32 {
    (scale.max(0.0) * 1024.0).round() as u32
}

pub struct MathImageCache {
    entries: FxHashMap<MathKey, Entry>,
    frame: u64,
    /// Pixel bytes of all drawn formulas kept.
    bytes: usize,
    /// Text color and window scale of the last frame.
    style: Option<([u8; 4], u32)>,
    /// The tab being drawn.
    tab: Rc<str>,
    /// Goes up whenever a kept formula changes (drawn, failed or dropped),
    /// so a line laid out around its formulas knows to lay out again.
    version: u64,
    next_request_id: u64,
}

struct Drawn {
    image: Arc<RenderImage>,
    width: u32,
    height: u32,
    baseline: u32,
}

impl MathImageCache {
    pub fn new(cx: &mut App) -> Entity<Self> {
        cx.new(|_| Self {
            entries: FxHashMap::default(),
            frame: 0,
            bytes: 0,
            style: None,
            tab: "".into(),
            version: 0,
            next_request_id: 0,
        })
    }

    /// Call once per editor frame, before [`Self::get`], with the tab shown
    /// and the color the editor draws formulas in. When the color or the window scale changes,
    /// formulas drawn for the old ones are dropped at once (they would never
    /// be shown again). Otherwise formulas not drawn in the last frame are
    /// dropped, oldest first, once more than a few hundred are kept or their
    /// pixels pass [`KEEP_OFF_SCREEN_BYTES`].
    pub fn begin_frame(&mut self, tab_id: &str, window: &mut Window, color: gpui::Hsla) {
        self.frame = self.frame.wrapping_add(1);
        if *self.tab != *tab_id {
            self.tab = tab_id.into();
        }
        let style = (color_bytes(color), scale_key(window.scale_factor()));
        if self.style.replace(style) != Some(style) && !self.entries.is_empty() {
            let stale: Vec<MathKey> = self
                .entries
                .iter()
                .filter(|(k, e)| (k.color, e.scale) != style)
                .map(|(k, _)| k.clone())
                .collect();
            for key in stale {
                self.remove(&key, window);
            }
        }
        if self.entries.len() <= KEEP_OFF_SCREEN && self.bytes <= KEEP_OFF_SCREEN_BYTES {
            return;
        }
        let mut old: Vec<(u64, usize, MathKey)> = self
            .entries
            .iter()
            .filter(|(_, e)| e.last_frame + 1 < self.frame)
            .map(|(k, e)| (e.last_frame, e.bytes(), k.clone()))
            .collect();
        old.sort_by_key(|(frame, _, _)| *frame);
        let mut off_screen_bytes: usize = old.iter().map(|(_, b, _)| b).sum();
        let mut count = self.entries.len();
        for (_, bytes, key) in old {
            if count <= KEEP_OFF_SCREEN && off_screen_bytes <= KEEP_OFF_SCREEN_BYTES {
                break;
            }
            self.remove(&key, window);
            count -= 1;
            off_screen_bytes -= bytes;
        }
    }

    /// Drop the formulas that closed tabs were the last to show: up to
    /// [`KEEP_OFF_SCREEN_BYTES`] would otherwise stay until the app quits.
    pub fn forget_tabs(&mut self, tab_ids: &[String], window: &mut Window) {
        let closed: Vec<MathKey> = self
            .entries
            .iter()
            .filter(|(_, e)| tab_ids.iter().any(|id| **id == *e.tab))
            .map(|(k, _)| k.clone())
            .collect();
        for key in closed {
            self.remove(&key, window);
        }
    }

    /// Drop one formula, and its texture.
    fn remove(&mut self, key: &MathKey, window: &mut Window) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes = self.bytes.saturating_sub(entry.bytes());
            self.version = self.version.wrapping_add(1);
            if let MathState::Ready(img) = entry.state {
                let _ = window.drop_image(img.image);
            }
        }
    }

    /// Goes up whenever a kept formula is drawn, fails or is dropped.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Mark formulas as shown this frame without asking for them again, for
    /// a line laid out in an earlier frame.
    pub fn touch<'a>(&mut self, keys: impl IntoIterator<Item = &'a MathKey>) {
        for key in keys {
            if let Some(entry) = self.entries.get_mut(key) {
                entry.shown(self.frame, &self.tab);
            }
        }
    }

    /// Apply a finished rasterization if it still matches the pending request
    /// for `key`. Returns `true` when the entry was updated.
    fn finish_request(
        &mut self,
        key: &MathKey,
        req_id: u64,
        scale: f32,
        drawn: Option<Drawn>,
    ) -> bool {
        let Some(entry) = self.entries.get_mut(key) else {
            return false;
        };
        if entry.request_id != req_id || !matches!(entry.state, MathState::Pending) {
            return false;
        }
        self.version = self.version.wrapping_add(1);
        if let Some(d) = &drawn {
            self.bytes += image_bytes(&d.image);
        }
        entry.state = match drawn {
            Some(d) => MathState::Ready(MathImage {
                image: d.image,
                size: size(px(d.width as f32 / scale), px(d.height as f32 / scale)),
                baseline: px(d.baseline as f32 / scale),
            }),
            None => MathState::Failed,
        };
        true
    }

    /// The formula's state, starting it on a background thread the first
    /// time it is asked for. `scale` is the window's device pixel ratio.
    pub fn get(
        &mut self,
        key: &MathKey,
        scale: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> MathState {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.shown(self.frame, &self.tab);
            return entry.state.clone();
        }
        self.next_request_id = self.next_request_id.wrapping_add(1);
        let req_id = self.next_request_id;
        self.entries.insert(
            key.clone(),
            Entry {
                state: MathState::Pending,
                last_frame: self.frame,
                tab: self.tab.clone(),
                scale: scale_key(scale),
                request_id: req_id,
            },
        );
        let latex = key.latex.clone();
        let mode = key.mode;
        let px_per_em = key.px_per_em_16 as f32 / 16.0;
        let color = key.color.map(|c| f32::from(c) / 255.0);
        let task = cx.background_executor().spawn(async move {
            let raster = renderer().raster(&latex, mode, px_per_em, color).ok()?;
            // The renderer keeps to this already; a bigger texture could
            // crash the GPU backend, so never hand one over.
            if raster.width > MAX_RASTER_SIDE || raster.height > MAX_RASTER_SIDE {
                return None;
            }
            let mut pixels = raster.rgba;
            // GPUI textures are BGRA.
            for p in pixels.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
            }
            let buffer = image::RgbaImage::from_raw(raster.width, raster.height, pixels)?;
            Some(Drawn {
                image: Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])),
                width: raster.width,
                height: raster.height,
                baseline: raster.baseline,
            })
        });
        let key = key.clone();
        let cache = cx.entity().downgrade();
        let view = window.current_view();
        let scale = scale.max(0.5);
        window
            .spawn(cx, async move |cx| {
                let drawn = task.await;
                let _ = cx.update(|_window, cx| {
                    let applied = cache
                        .update(cx, |cache, _| {
                            cache.finish_request(&key, req_id, scale, drawn)
                        })
                        .unwrap_or(false);
                    if applied {
                        cx.notify(view);
                    }
                });
            })
            .detach();
        MathState::Pending
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Pixel bytes of the drawn formulas kept.
    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Keep a blank `width` by `height` picture as `key`, drawn at `scale`.
    #[cfg(test)]
    pub fn insert_drawn(&mut self, key: MathKey, width: u32, height: u32, scale: f32) {
        let buffer = image::RgbaImage::new(width, height);
        let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
        self.next_request_id = self.next_request_id.wrapping_add(1);
        let req_id = self.next_request_id;
        self.bytes += image_bytes(&image);
        self.version = self.version.wrapping_add(1);
        if let Some(old) = self.entries.insert(
            key,
            Entry {
                state: MathState::Ready(MathImage {
                    image,
                    size: size(px(width as f32), px(height as f32)),
                    baseline: px(0.0),
                }),
                last_frame: self.frame,
                tab: self.tab.clone(),
                scale: scale_key(scale),
                request_id: req_id,
            },
        ) {
            self.bytes = self.bytes.saturating_sub(old.bytes());
        }
    }

    /// The state of a formula already asked for, without starting it.
    pub fn peek(&self, key: &MathKey) -> Option<MathState> {
        self.entries.get(key).map(|e| e.state.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cache() -> MathImageCache {
        MathImageCache {
            entries: FxHashMap::default(),
            frame: 1,
            bytes: 0,
            style: None,
            tab: "".into(),
            version: 0,
            next_request_id: 0,
        }
    }

    fn insert_pending(cache: &mut MathImageCache, key: &MathKey, scale: f32) -> u64 {
        cache.next_request_id = cache.next_request_id.wrapping_add(1);
        let req_id = cache.next_request_id;
        cache.entries.insert(
            key.clone(),
            Entry {
                state: MathState::Pending,
                last_frame: cache.frame,
                tab: cache.tab.clone(),
                scale: scale_key(scale),
                request_id: req_id,
            },
        );
        req_id
    }

    fn dummy_drawn(width: u32, height: u32) -> Drawn {
        let buffer = image::RgbaImage::new(width, height);
        Drawn {
            image: Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])),
            width,
            height,
            baseline: height / 2,
        }
    }

    #[test]
    fn finish_request_ignores_stale_or_already_ready_completions() {
        let mut cache = test_cache();
        let color = gpui::hsla(0.0, 0.0, 0.2, 1.0);
        let key = MathKey::new("x^2", MathMode::Inline, 20.0, color);

        // Request 1 starts at scale 1.0, then gets superseded by request 2 at scale 2.0.
        let req1 = insert_pending(&mut cache, &key, 1.0);
        let req2 = insert_pending(&mut cache, &key, 2.0);
        assert_ne!(req1, req2);

        // Stale request 1 finishes first: must be ignored without touching state/bytes/version.
        assert!(!cache.finish_request(&key, req1, 1.0, Some(dummy_drawn(40, 20))));
        assert!(matches!(cache.peek(&key), Some(MathState::Pending)));
        assert_eq!(cache.bytes(), 0);
        assert_eq!(cache.version(), 0);

        // Current request 2 finishes: applied with scale 2.0 logical size and exact pixel bytes.
        assert!(cache.finish_request(&key, req2, 2.0, Some(dummy_drawn(80, 40))));
        let expected_bytes = 80 * 40 * 4;
        assert_eq!(cache.bytes(), expected_bytes);
        assert_eq!(cache.version(), 1);
        match cache.peek(&key) {
            Some(MathState::Ready(img)) => {
                assert_eq!(img.size, size(px(40.0), px(20.0)));
                assert_eq!(img.baseline, px(10.0));
            }
            _ => panic!("expected Ready entry"),
        }

        // Duplicate or late completion once Ready (same or different request_id) must be ignored.
        assert!(!cache.finish_request(&key, req2, 2.0, Some(dummy_drawn(16, 16))));
        assert!(!cache.finish_request(&key, req1, 1.0, Some(dummy_drawn(16, 16))));
        assert!(!cache.finish_request(&key, req2, 2.0, None));
        assert_eq!(cache.bytes(), expected_bytes);
        assert_eq!(cache.version(), 1);
        match cache.peek(&key) {
            Some(MathState::Ready(img)) => {
                assert_eq!(img.size, size(px(40.0), px(20.0)));
            }
            _ => panic!("expected Ready entry to remain intact"),
        }

        // Completion for an evicted (missing) key must also be ignored.
        let evicted = MathKey::new("y^2", MathMode::Inline, 20.0, color);
        assert!(!cache.finish_request(&evicted, 99, 1.0, Some(dummy_drawn(32, 32))));
        assert_eq!(cache.bytes(), expected_bytes);
        assert_eq!(cache.version(), 1);
    }
}
