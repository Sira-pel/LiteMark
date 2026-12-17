//! Formulas drawn for the editor. Each one is drawn once on a background
//! thread, never while a key is being handled, and kept for the frames that
//! show it again. Until it is ready the editor shows the formula's source.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{px, size, App, AppContext, Context, Entity, Pixels, RenderImage, Size, Window};

use crate::markdown::math::{renderer, MathMode};

/// Formulas kept once they leave the screen. A note rarely shows more than a
/// few dozen at once; each kept formula is a small texture.
const KEEP_OFF_SCREEN: usize = 256;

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
        let rgba = gpui::Rgba::from(color);
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        Self {
            latex: Arc::from(latex),
            mode,
            px_per_em_16: (px_per_em * 16.0).round().max(1.0) as u32,
            color: [byte(rgba.r), byte(rgba.g), byte(rgba.b), byte(rgba.a)],
        }
    }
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
}

pub struct MathImageCache {
    entries: HashMap<MathKey, Entry>,
    frame: u64,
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
            entries: HashMap::new(),
            frame: 0,
        })
    }

    /// Call once per editor frame, before [`Self::get`]. Formulas not drawn
    /// in the last frame are dropped once more than a few hundred are kept.
    pub fn begin_frame(&mut self, window: &mut Window) {
        self.frame = self.frame.wrapping_add(1);
        if self.entries.len() <= KEEP_OFF_SCREEN {
            return;
        }
        let mut old: Vec<(u64, MathKey)> = self
            .entries
            .iter()
            .filter(|(_, e)| e.last_frame + 1 < self.frame)
            .map(|(k, e)| (e.last_frame, k.clone()))
            .collect();
        old.sort_by_key(|(frame, _)| *frame);
        let excess = self.entries.len() - KEEP_OFF_SCREEN;
        for (_, key) in old.into_iter().take(excess) {
            if let Some(Entry {
                state: MathState::Ready(img),
                ..
            }) = self.entries.remove(&key)
            {
                let _ = window.drop_image(img.image);
            }
        }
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
        let frame = self.frame;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_frame = frame;
            return entry.state.clone();
        }
        self.entries.insert(
            key.clone(),
            Entry {
                state: MathState::Pending,
                last_frame: frame,
            },
        );
        let latex = key.latex.clone();
        let mode = key.mode;
        let px_per_em = key.px_per_em_16 as f32 / 16.0;
        let color = key.color.map(|c| f32::from(c) / 255.0);
        let task = cx.background_executor().spawn(async move {
            let raster = renderer().raster(&latex, mode, px_per_em, color).ok()?;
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
                    let _ = cache.update(cx, |cache, _| {
                        if let Some(entry) = cache.entries.get_mut(&key) {
                            entry.state = match drawn {
                                Some(d) => MathState::Ready(MathImage {
                                    image: d.image,
                                    size: size(
                                        px(d.width as f32 / scale),
                                        px(d.height as f32 / scale),
                                    ),
                                    baseline: px(d.baseline as f32 / scale),
                                }),
                                None => MathState::Failed,
                            };
                        }
                    });
                    cx.notify(view);
                });
            })
            .detach();
        MathState::Pending
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The state of a formula already asked for, without starting it.
    pub fn peek(&self, key: &MathKey) -> Option<MathState> {
        self.entries.get(key).map(|e| e.state.clone())
    }
}
