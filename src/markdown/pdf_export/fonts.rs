//! Bundled Ubuntu/Ubuntu Mono font loading, lazy system-font fallback, and
//! `rustybuzz` text shaping for PDF export.

use crate::fxhash::{FxHashMap, FxHashSet};
use crate::{load_bundled_font_bytes, BundledFont};
use krilla::text::{Font as KrillaFont, GlyphId, KrillaGlyph};
use rustybuzz::{Direction, UnicodeBuffer};
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::sync::Arc;

/// Logical font style requested by the PDF layout engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum FontRole {
    Regular,
    Italic,
    Bold,
    BoldItalic,
    MonoRegular,
    MonoItalic,
    MonoBold,
    MonoBoldItalic,
}

impl FontRole {
    pub(crate) fn from_style(bold: bool, italic: bool, mono: bool) -> Self {
        match (mono, bold, italic) {
            (false, false, false) => Self::Regular,
            (false, false, true) => Self::Italic,
            (false, true, false) => Self::Bold,
            (false, true, true) => Self::BoldItalic,
            (true, false, false) => Self::MonoRegular,
            (true, false, true) => Self::MonoItalic,
            (true, true, false) => Self::MonoBold,
            (true, true, true) => Self::MonoBoldItalic,
        }
    }

    pub(crate) fn is_mono(self) -> bool {
        matches!(
            self,
            Self::MonoRegular | Self::MonoItalic | Self::MonoBold | Self::MonoBoldItalic
        )
    }

    pub(crate) fn is_bold(self) -> bool {
        matches!(
            self,
            Self::Bold | Self::BoldItalic | Self::MonoBold | Self::MonoBoldItalic
        )
    }

    pub(crate) fn is_italic(self) -> bool {
        matches!(
            self,
            Self::Italic | Self::BoldItalic | Self::MonoItalic | Self::MonoBoldItalic
        )
    }

    fn bundled(self) -> BundledFont {
        match self {
            Self::Regular => BundledFont::Regular,
            Self::Italic => BundledFont::Italic,
            Self::Bold => BundledFont::Bold,
            Self::BoldItalic => BundledFont::BoldItalic,
            Self::MonoRegular => BundledFont::MonoRegular,
            Self::MonoItalic => BundledFont::MonoItalic,
            Self::MonoBold => BundledFont::MonoBold,
            Self::MonoBoldItalic => BundledFont::MonoBoldItalic,
        }
    }
}

type RbFace<'a> = rustybuzz::Face<'a>;

self_cell::self_cell!(
    /// A `rustybuzz` face parsed once and kept next to the font bytes it
    /// borrows, so shaping and glyph lookups don't re-parse the font each call.
    struct ShapingFace {
        owner: Arc<Vec<u8>>,
        #[covariant]
        dependent: RbFace,
    }
);

/// One loaded font face shared between `rustybuzz` shaping and `krilla` output.
pub(crate) struct LoadedFace {
    pub(crate) krilla_font: KrillaFont,
    shaping: ShapingFace,
    pub(crate) units_per_em: f32,
    pub(crate) ascent_ratio: f32,
    pub(crate) descent_ratio: f32,
}

impl LoadedFace {
    fn from_bytes(data: Arc<Vec<u8>>, index: u32) -> Option<Self> {
        let krilla_font = KrillaFont::new(data.clone().into(), index)?;
        let shaping = ShapingFace::try_new(data, |bytes| {
            rustybuzz::Face::from_slice(bytes, index).ok_or(())
        })
        .ok()?;
        // rustybuzz's own `units_per_em()` returns i32; read metrics from
        // the underlying ttf-parser face.
        let parsed: &ttf_parser::Face = shaping.borrow_dependent();
        let units_per_em = f32::from(parsed.units_per_em()).max(1.0);
        let ascent_ratio = (f32::from(parsed.ascender()) / units_per_em).clamp(0.5, 1.3);
        let descent_ratio = (f32::from(-parsed.descender()) / units_per_em).clamp(0.1, 0.6);
        Some(Self {
            krilla_font,
            shaping,
            units_per_em,
            ascent_ratio,
            descent_ratio,
        })
    }

    fn has_glyph(&self, ch: char) -> bool {
        self.shaping
            .borrow_dependent()
            .glyph_index(ch)
            .is_some_and(|gid| gid.0 != 0)
    }
}

/// One shaped run of text rendered with a single font face.
#[derive(Debug, Clone)]
pub(crate) struct ShapedFontRun {
    pub(crate) face_idx: usize,
    pub(crate) text: String,
    pub(crate) glyphs: Vec<KrillaGlyph>,
    pub(crate) width: f32,
}

/// Manages bundled fonts and lazy OS fallback fonts for a single PDF export.
pub(crate) struct FontBook {
    faces: Vec<LoadedFace>,
    bundled_map: FxHashMap<FontRole, usize>,
    /// Lazily loaded PDF fallback. The inner `None` records a failed load.
    khmer_face: Option<Option<usize>>,
    system_db: Option<fontdb::Database>,
    /// System face IDs already loaded into `self.faces` (`None` = unloadable).
    system_loaded: FxHashMap<fontdb::ID, Option<usize>>,
    /// Character tables of the system faces looked into but not loaded, so
    /// the next missing character doesn't open every font file again.
    system_cmaps: FxHashMap<fontdb::ID, Box<[u8]>>,
    /// Cached face index for `(is_mono, is_bold, is_italic, ch)` fallback queries.
    char_fallback: FxHashMap<(bool, bool, bool, char), Option<usize>>,
    /// Characters no installed font covers. Every style probes the same set
    /// of system faces, so one miss means a miss for all styles.
    uncovered: FxHashSet<char>,
    /// Ordered candidate system face IDs grouped by `(is_mono, is_bold, is_italic)` priority.
    system_candidates: FxHashMap<(bool, bool, bool), Vec<fontdb::ID>>,
    /// Shape plans reused across runs, keyed by `(face_idx, is_rtl, script)`.
    /// Building a plan is the costliest part of a short shaping call.
    plans: FxHashMap<(usize, bool, rustybuzz::Script), rustybuzz::ShapePlan>,
    /// Measured widths of words and spaces, keyed by `(role, font size bits)`
    /// then text. Line wrapping measures every word, and prose repeats most
    /// of them; cleared once it grows past [`WIDTH_CACHE_LIMIT`] entries.
    /// The inner map is keyed by document text, so it keeps std's randomly
    /// seeded hasher: crafted words can't be made to collide and slow export.
    width_cache: FxHashMap<(FontRole, u32), HashMap<Box<str>, f32>>,
    width_cache_len: usize,
    /// Reusable HarfBuzz shaping buffer returned via `GlyphBuffer::clear()`
    /// so repeated shaping and width measurement don't reallocate per call.
    unicode_buf: Option<UnicodeBuffer>,
}

/// Most cached word widths kept before the cache is cleared.
const WIDTH_CACHE_LIMIT: usize = 32_768;

impl FontBook {
    pub(crate) fn new() -> Result<Self, String> {
        let mut faces = Vec::with_capacity(9);
        let mut bundled_map = FxHashMap::with_capacity_and_hasher(9, Default::default());
        if let Some(bytes) = load_bundled_font_bytes(FontRole::Regular.bundled()) {
            if let Some(face) = LoadedFace::from_bytes(Arc::new(bytes), 0) {
                faces.push(face);
                bundled_map.insert(FontRole::Regular, 0);
            }
        }
        if !bundled_map.contains_key(&FontRole::Regular) {
            return Err("Couldn't load bundled fonts for PDF export.".into());
        }
        Ok(Self {
            faces,
            bundled_map,
            khmer_face: None,
            system_db: None,
            system_loaded: FxHashMap::default(),
            system_cmaps: FxHashMap::default(),
            char_fallback: FxHashMap::default(),
            uncovered: FxHashSet::default(),
            system_candidates: FxHashMap::default(),
            plans: FxHashMap::default(),
            width_cache: FxHashMap::default(),
            width_cache_len: 0,
            unicode_buf: Some(UnicodeBuffer::new()),
        })
    }

    pub(crate) fn face(&self, idx: usize) -> &LoadedFace {
        &self.faces[idx]
    }

    pub(crate) fn primary_face_idx(&mut self, role: FontRole) -> usize {
        if let Some(&idx) = self.bundled_map.get(&role) {
            return idx;
        }
        if let Some(bytes) = load_bundled_font_bytes(role.bundled()) {
            if let Some(face) = LoadedFace::from_bytes(Arc::new(bytes), 0) {
                let idx = self.faces.len();
                self.faces.push(face);
                self.bundled_map.insert(role, idx);
                return idx;
            }
        }
        let fallback = self
            .bundled_map
            .get(&FontRole::Regular)
            .copied()
            .unwrap_or(0);
        self.bundled_map.insert(role, fallback);
        fallback
    }

    pub(crate) fn ascent(&mut self, role: FontRole, font_size: f32) -> f32 {
        let idx = self.primary_face_idx(role);
        self.faces[idx].ascent_ratio * font_size
    }

    pub(crate) fn descent(&mut self, role: FontRole, font_size: f32) -> f32 {
        let idx = self.primary_face_idx(role);
        self.faces[idx].descent_ratio * font_size
    }

    /// Shape `text` with `role` at `font_size`, automatically splitting into
    /// fallback font runs and RTL/LTR direction runs when needed.
    pub(crate) fn shape_text(
        &mut self,
        text: &str,
        role: FontRole,
        font_size: f32,
    ) -> Vec<ShapedFontRun> {
        if text.is_empty() {
            return Vec::new();
        }
        let primary = self.primary_face_idx(role);

        // Fast path: pure ASCII is always covered by bundled Ubuntu / Ubuntu Mono
        // and is always LTR.
        if text.is_ascii() {
            let run = self.shape_single_run(primary, text, font_size, false);
            return vec![run];
        }

        // Partition into contiguous `(face_idx, is_rtl)` runs.
        let mut runs: Vec<(usize, bool, usize, usize)> = Vec::new();
        let mut prev_face = primary;
        let mut prev_rtl = false;

        for (byte_idx, ch) in text.char_indices() {
            let char_end = byte_idx + ch.len_utf8();
            let face_idx = self.pick_face_for_run_char(ch, role, primary, prev_face);
            let is_rtl = next_rtl_state(ch, prev_rtl);

            if let Some(last) = runs.last_mut() {
                if last.0 == face_idx && last.1 == is_rtl {
                    last.3 = char_end;
                    prev_face = face_idx;
                    prev_rtl = is_rtl;
                    continue;
                }
            }
            runs.push((face_idx, is_rtl, byte_idx, char_end));
            prev_face = face_idx;
            prev_rtl = is_rtl;
        }

        runs.into_iter()
            .map(|(face_idx, is_rtl, start, end)| {
                self.shape_single_run(face_idx, &text[start..end], font_size, is_rtl)
            })
            .collect()
    }

    /// Measure the shaped advance width of `text` without allocating
    /// `ShapedFontRun`, `KrillaGlyph` vectors, or intermediate run lists.
    fn measure_text_width(&mut self, text: &str, role: FontRole, font_size: f32) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let primary = self.primary_face_idx(role);
        if text.is_ascii() {
            return self.measure_single_run(primary, text, font_size, false);
        }

        let mut total = 0.0f32;
        let mut prev_face = primary;
        let mut prev_rtl = false;
        let mut cur_run: Option<(usize, bool, usize, usize)> = None;

        for (byte_idx, ch) in text.char_indices() {
            let char_end = byte_idx + ch.len_utf8();
            let face_idx = self.pick_face_for_run_char(ch, role, primary, prev_face);
            let is_rtl = next_rtl_state(ch, prev_rtl);
            prev_face = face_idx;
            prev_rtl = is_rtl;

            if let Some((rf, rrtl, rstart, rend)) = cur_run {
                if rf == face_idx && rrtl == is_rtl {
                    cur_run = Some((rf, rrtl, rstart, char_end));
                } else {
                    total += self.measure_single_run(rf, &text[rstart..rend], font_size, rrtl);
                    cur_run = Some((face_idx, is_rtl, byte_idx, char_end));
                }
            } else {
                cur_run = Some((face_idx, is_rtl, byte_idx, char_end));
            }
        }
        if let Some((rf, rrtl, rstart, rend)) = cur_run {
            total += self.measure_single_run(rf, &text[rstart..rend], font_size, rrtl);
        }
        total
    }

    #[inline]
    fn pick_face_for_run_char(
        &mut self,
        ch: char,
        role: FontRole,
        primary: usize,
        prev_face: usize,
    ) -> usize {
        if ch.is_control() || is_neutral_whitespace(ch) {
            // Keep spaces/controls in the primary face (or current run) so
            // words don't fragment unnecessarily.
            if self.faces[prev_face].has_glyph(ch) {
                prev_face
            } else {
                primary
            }
        } else if is_combining_or_joiner(ch) {
            // Keep combining marks / ZWJ / variation selectors with the
            // preceding base character's face when that face supports them.
            if self.faces[prev_face].has_glyph(ch) {
                prev_face
            } else {
                self.resolve_face_for_char(ch, role, primary)
            }
        } else {
            self.resolve_face_for_char(ch, role, primary)
        }
    }

    pub(crate) fn measure_width(&mut self, text: &str, role: FontRole, font_size: f32) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let key = (role, font_size.to_bits());
        if let Some(&w) = self.width_cache.get(&key).and_then(|m| m.get(text)) {
            return w;
        }
        let w = self.measure_text_width(text, role, font_size);
        if self.width_cache_len >= WIDTH_CACHE_LIMIT {
            self.width_cache.clear();
            self.width_cache_len = 0;
        }
        self.width_cache
            .entry(key)
            .or_default()
            .insert(Box::<str>::from(text), w);
        self.width_cache_len += 1;
        w
    }

    /// Free what only the layout needed, before the PDF is written.
    pub(crate) fn finish_layout(&mut self) {
        self.system_cmaps = FxHashMap::default();
        self.width_cache.clear();
        self.width_cache.shrink_to_fit();
        self.width_cache_len = 0;
    }

    fn resolve_face_for_char(&mut self, ch: char, role: FontRole, primary: usize) -> usize {
        if self.faces[primary].has_glyph(ch) {
            return primary;
        }
        // Check bundled Regular as a cheap secondary fallback (e.g. if Bold/Mono
        // is missing a symbol that Ubuntu Regular has).
        let regular = self.primary_face_idx(FontRole::Regular);
        if regular != primary && self.faces[regular].has_glyph(ch) {
            return regular;
        }
        if matches!(ch, '\u{1780}'..='\u{17ff}' | '\u{19e0}'..='\u{19ff}') {
            let khmer = if let Some(face) = self.khmer_face {
                face
            } else {
                let loaded = load_bundled_font_bytes(BundledFont::Khmer)
                    .and_then(|bytes| LoadedFace::from_bytes(Arc::new(bytes), 0))
                    .map(|face| {
                        let idx = self.faces.len();
                        self.faces.push(face);
                        idx
                    });
                self.khmer_face = Some(loaded);
                loaded
            };
            if let Some(idx) = khmer.filter(|&idx| self.faces[idx].has_glyph(ch)) {
                return idx;
            }
        }

        let key = (role.is_mono(), role.is_bold(), role.is_italic(), ch);
        if let Some(&cached) = self.char_fallback.get(&key) {
            return cached.unwrap_or(primary);
        }

        if self.uncovered.contains(&ch) {
            return primary;
        }
        let found = self.find_system_fallback(ch, role);
        if found.is_none() {
            self.uncovered.insert(ch);
        }
        self.char_fallback.insert(key, found);
        found.unwrap_or(primary)
    }

    fn ensure_system_db(&mut self) {
        if self.system_db.is_none() {
            let mut db = fontdb::Database::new();
            db.load_system_fonts();
            self.system_db = Some(db);
        }
    }

    fn find_system_fallback(&mut self, ch: char, role: FontRole) -> Option<usize> {
        self.ensure_system_db();
        let style_key = (role.is_mono(), role.is_bold(), role.is_italic());

        if !self.system_candidates.contains_key(&style_key) {
            let db = self.system_db.as_ref()?;
            let want_mono = role.is_mono();
            let want_bold = role.is_bold();
            let want_italic = role.is_italic();

            let mut scored: Vec<(i32, fontdb::ID)> = db
                .faces()
                .map(|info| {
                    let mut score = 0i32;
                    if info.monospaced == want_mono {
                        score += 10;
                    }
                    let face_bold = info.weight.0 >= 600;
                    if face_bold == want_bold {
                        score += 6;
                    }
                    let face_italic = info.style != fontdb::Style::Normal;
                    if face_italic == want_italic {
                        score += 4;
                    }
                    // Prefer standard proportional / readable system families
                    // (Segoe UI, Noto, Sarabun/Leelawadee/Tahoma, Yu Gothic, PingFang,
                    // DejaVu, Liberation, Arial, etc.) ahead of exotic display fonts.
                    let family = info.families.first().map(|(f, _)| f.as_str()).unwrap_or("");
                    if is_preferred_fallback_family(family) {
                        score += 8;
                    }
                    (score, info.id)
                })
                .collect();
            scored.sort_by_key(|a| std::cmp::Reverse(a.0));
            self.system_candidates
                .insert(style_key, scored.into_iter().map(|(_, id)| id).collect());
        }

        // Borrow disjoint fields so we never clone the candidate list on misses.
        let candidates = self.system_candidates.get(&style_key)?;
        let db = self.system_db.as_ref()?;

        // First check system faces we've ALREADY loaded into `self.faces`!
        for &id in candidates {
            if let Some(&Some(face_idx)) = self.system_loaded.get(&id) {
                if self.faces[face_idx].has_glyph(ch) {
                    return Some(face_idx);
                }
            }
        }

        // Otherwise probe unloaded system faces until one covers `ch`.
        for &id in candidates {
            if self.system_loaded.contains_key(&id) {
                continue;
            }
            let cmap = match self.system_cmaps.entry(id) {
                Entry::Occupied(known) => known.into_mut(),
                Entry::Vacant(new) => match db.with_face_data(id, face_cmap) {
                    Some(cmap) => new.insert(cmap),
                    // Unreadable font file: skip it for good rather than ending
                    // the search (and wrongly treating `ch` as uncovered).
                    None => {
                        self.system_loaded.insert(id, None);
                        continue;
                    }
                },
            };
            if !cmap_covers(cmap, ch) {
                continue;
            }
            // Load this face into `self.faces`.
            self.system_cmaps.remove(&id);
            let loaded_bytes = db.with_face_data(id, |data, index| (data.to_vec(), index));
            let Some((bytes, index)) = loaded_bytes else {
                self.system_loaded.insert(id, None);
                continue;
            };
            match LoadedFace::from_bytes(Arc::new(bytes), index) {
                Some(face) => {
                    let idx = self.faces.len();
                    self.faces.push(face);
                    self.system_loaded.insert(id, Some(idx));
                    return Some(idx);
                }
                None => {
                    self.system_loaded.insert(id, None);
                }
            }
        }
        None
    }

    fn measure_single_run(
        &mut self,
        face_idx: usize,
        text: &str,
        font_size: f32,
        is_rtl: bool,
    ) -> f32 {
        let mut buffer = self.unicode_buf.take().unwrap_or_default();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        if is_rtl {
            buffer.set_direction(Direction::RightToLeft);
        } else {
            buffer.set_direction(Direction::LeftToRight);
        }
        let dir = buffer.direction();
        let script = buffer.script();
        let face = &self.faces[face_idx];
        let rb_face = face.shaping.borrow_dependent();
        let plan = self
            .plans
            .entry((face_idx, is_rtl, script))
            .or_insert_with(|| rustybuzz::ShapePlan::new(rb_face, dir, Some(script), None, &[]));
        let output = rustybuzz::shape_with_plan(rb_face, plan, buffer);

        let upem = face.units_per_em;
        let mut total_advance = 0.0f32;
        for pos in output.glyph_positions() {
            let x_adv = pos.x_advance as f32 / upem;
            total_advance += x_adv * font_size;
        }
        self.unicode_buf = Some(output.clear());
        total_advance
    }

    fn shape_single_run(
        &mut self,
        face_idx: usize,
        text: &str,
        font_size: f32,
        is_rtl: bool,
    ) -> ShapedFontRun {
        let mut buffer = self.unicode_buf.take().unwrap_or_default();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        if is_rtl {
            buffer.set_direction(Direction::RightToLeft);
        } else {
            buffer.set_direction(Direction::LeftToRight);
        }
        let dir = buffer.direction();
        let script = buffer.script();
        let face = &self.faces[face_idx];
        let rb_face = face.shaping.borrow_dependent();
        let plan = self
            .plans
            .entry((face_idx, is_rtl, script))
            .or_insert_with(|| rustybuzz::ShapePlan::new(rb_face, dir, Some(script), None, &[]));
        let output = rustybuzz::shape_with_plan(rb_face, plan, buffer);

        let positions = output.glyph_positions();
        let infos = output.glyph_infos();
        let upem = face.units_per_em;

        let mut glyphs = Vec::with_capacity(output.len());
        let mut total_advance = 0.0f32;

        for i in 0..output.len() {
            let pos = positions[i];
            let info = infos[i];
            let start = (info.cluster as usize).min(text.len());
            let end = if dir == Direction::LeftToRight {
                let mut e = i + 1;
                while e < infos.len() && infos[e].cluster == info.cluster {
                    e += 1;
                }
                infos
                    .get(e)
                    .map_or(text.len(), |next| (next.cluster as usize).min(text.len()))
            } else {
                let mut e = i;
                let mut next_cluster = None;
                while e > 0 {
                    e -= 1;
                    if infos[e].cluster != info.cluster {
                        next_cluster = Some((infos[e].cluster as usize).min(text.len()));
                        break;
                    }
                }
                next_cluster.unwrap_or(text.len())
            };
            let end = end.clamp(start, text.len());

            let x_adv = pos.x_advance as f32 / upem;
            let x_off = pos.x_offset as f32 / upem;
            let y_off = pos.y_offset as f32 / upem;
            let y_adv = pos.y_advance as f32 / upem;
            total_advance += x_adv * font_size;

            glyphs.push(KrillaGlyph::new(
                GlyphId::new(info.glyph_id),
                x_adv,
                x_off,
                y_off,
                y_adv,
                start..end,
                None,
            ));
        }

        self.unicode_buf = Some(output.clear());

        ShapedFontRun {
            face_idx,
            text: text.to_string(),
            glyphs,
            width: total_advance,
        }
    }
}

#[inline]
fn next_rtl_state(ch: char, prev_rtl: bool) -> bool {
    if is_strong_rtl(ch) {
        true
    } else if is_strong_ltr(ch) {
        false
    } else {
        prev_rtl
    }
}

fn is_neutral_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\u{00A0}')
}

fn is_combining_or_joiner(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0300..=0x036F   // Combining Diacritical Marks
        | 0x0591..=0x05BD // Hebrew marks
        | 0x064B..=0x065F // Arabic harakat
        | 0x0E31          // Thai Mai Han-Akat
        | 0x0E34..=0x0E3A // Thai combining vowels
        | 0x0E47..=0x0E4E // Thai tone/diacritic marks
        | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF
        | 0x200C..=0x200D // ZWNJ / ZWJ
        | 0x20D0..=0x20FF
        | 0xFE00..=0xFE0F // Variation Selectors
        | 0xFE20..=0xFE2F
    )
}

fn is_strong_rtl(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0590..=0x05FF   // Hebrew
        | 0x0600..=0x06FF // Arabic
        | 0x0750..=0x077F // Arabic Supplement
        | 0x08A0..=0x08FF // Arabic Extended-A
        | 0xFB50..=0xFDFF // Arabic Presentation Forms-A
        | 0xFE70..=0xFEFF // Arabic Presentation Forms-B
    )
}

fn is_strong_ltr(ch: char) -> bool {
    ch.is_ascii_alphabetic()
        || matches!(
            ch as u32,
            0x00C0..=0x024F   // Latin Extended
            | 0x0370..=0x052F // Greek & Cyrillic
            | 0x0E00..=0x0E7F // Thai
            | 0x1E00..=0x1EFF // Vietnamese Latin Extended Additional
            | 0x3040..=0x30FF // Hiragana / Katakana
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xAC00..=0xD7AF // Hangul
        )
}

#[inline]
fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn is_preferred_fallback_family(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "noto ",
        "segoe ui",
        "leelawadee",
        "sarabun",
        "tahoma",
        "microsoft yahei",
        "yu gothic",
        "malgun gothic",
        "pingfang",
        "hiragino",
        "apple sd gothic",
        "dejavu ",
        "liberation ",
        "arial",
        "sf pro",
        "helvetica",
    ];
    PREFIXES
        .iter()
        .any(|p| starts_with_ignore_ascii_case(name, p))
}

/// A copy of the face's character table; empty for one that can't be used.
fn face_cmap(data: &[u8], index: u32) -> Box<[u8]> {
    ttf_parser::Face::parse(data, index)
        .ok()
        .and_then(|face| face.raw_face().table(ttf_parser::Tag::from_bytes(b"cmap")))
        .map_or_else(Box::default, Box::from)
}

/// [`ttf_parser::Face::glyph_index`] finds a glyph for `ch`, from the face's
/// character table alone.
fn cmap_covers(cmap: &[u8], ch: char) -> bool {
    ttf_parser::cmap::Table::parse(cmap).is_some_and(|table| {
        table
            .subtables
            .into_iter()
            .filter(|subtable| subtable.is_unicode())
            .find_map(|subtable| subtable.glyph_index(u32::from(ch)))
            .is_some_and(|glyph| glyph.0 != 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character no font has opened every font file again: seconds for
    /// a few hundred of them.
    #[test]
    fn a_second_missing_character_opens_no_font_file() {
        let file = std::env::temp_dir().join(format!("litemark-font-{}.ttf", std::process::id()));
        std::fs::write(&file, load_bundled_font_bytes(BundledFont::Khmer).unwrap()).unwrap();
        let mut db = fontdb::Database::new();
        db.load_font_file(&file).unwrap();
        let id = db.faces().next().expect("one face").id;
        let mut book = FontBook::new().unwrap();
        book.system_db = Some(db);

        let role = FontRole::Regular;
        assert_eq!(book.find_system_fallback('\u{50000}', role), None);
        let hidden = file.with_extension("hidden");
        std::fs::rename(&file, &hidden).unwrap();
        assert_eq!(book.find_system_fallback('\u{50001}', role), None);
        assert!(
            !book.system_loaded.contains_key(&id),
            "the file was opened again, and not found"
        );

        // A character the font does have still loads it.
        std::fs::rename(&hidden, &file).unwrap();
        let face = book.find_system_fallback('ក', role).expect("found");
        assert!(book.face(face).has_glyph('ក'));
        assert!(book.system_cmaps.is_empty());
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn a_character_table_answers_as_the_whole_font_does() {
        for font in [BundledFont::Khmer, FontRole::MonoRegular.bundled()] {
            let bytes = load_bundled_font_bytes(font).unwrap();
            let face = ttf_parser::Face::parse(&bytes, 0).unwrap();
            let cmap = face_cmap(&bytes, 0);
            let mut covered = 0;
            for ch in '\0'..='\u{1ffff}' {
                let whole = face.glyph_index(ch).is_some_and(|glyph| glyph.0 != 0);
                assert_eq!(cmap_covers(&cmap, ch), whole, "{ch:?}");
                covered += usize::from(whole);
            }
            assert!(covered > 50, "{covered}");
        }
        assert!(face_cmap(b"not a font", 0).is_empty());
        assert!(!cmap_covers(&[], 'a'));
    }

    #[test]
    fn khmer_shapes_without_system_fonts() {
        let mut book = FontBook::new().unwrap();
        book.system_db = Some(fontdb::Database::new());
        assert!(book.khmer_face.is_none());
        let runs = book.shape_text("សួស្តី កម្ពុជា", FontRole::Regular, 12.0);
        assert!(book.khmer_face.flatten().is_some());
        let glyphs: Vec<_> = runs.iter().flat_map(|run| &run.glyphs).collect();
        assert!(!glyphs.is_empty());
        assert!(glyphs.iter().all(|glyph| glyph.glyph_id != GlyphId::new(0)));
    }

    #[test]
    fn font_book_loads_only_regular_eagerly_and_others_lazily() {
        let mut book = FontBook::new().expect("regular font loads");
        assert_eq!(book.faces.len(), 1);
        assert_eq!(book.primary_face_idx(FontRole::Regular), 0);
        assert_eq!(book.faces.len(), 1);

        let bold_idx = book.primary_face_idx(FontRole::Bold);
        assert_eq!(bold_idx, 1);
        assert_eq!(book.faces.len(), 2);
        // Repeated lookup hits the cache without decompressing again.
        assert_eq!(book.primary_face_idx(FontRole::Bold), bold_idx);
        assert_eq!(book.faces.len(), 2);

        let mono_idx = book.primary_face_idx(FontRole::MonoRegular);
        assert_eq!(mono_idx, 2);
        assert_eq!(book.faces.len(), 3);
    }

    #[test]
    fn measure_width_is_bit_exact_with_shape_text() {
        let mut book = FontBook::new().unwrap();
        book.system_db = Some(fontdb::Database::new());
        let samples = [
            "",
            "hello world",
            "café naïve e\u{0301}",
            "Hello សួស្តី កម្ពុជា world",
            "mix 123 مرحبا test",
        ];
        for sample in samples {
            for role in [FontRole::Regular, FontRole::Bold, FontRole::MonoRegular] {
                let measured = book.measure_width(sample, role, 11.5);
                let shaped: f32 = book
                    .shape_text(sample, role, 11.5)
                    .iter()
                    .map(|r| r.width)
                    .sum();
                if sample.is_empty() {
                    assert_eq!(measured, 0.0);
                    assert_eq!(shaped, 0.0);
                } else {
                    assert_eq!(
                        measured.to_bits(),
                        shaped.to_bits(),
                        "width mismatch for {sample:?} ({role:?}): measured={measured} shaped={shaped}"
                    );
                }
            }
        }
    }
}
