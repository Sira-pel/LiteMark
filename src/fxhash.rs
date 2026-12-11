//! Lightweight, zero-dependency fast non-cryptographic hasher for bounded
//! internal caches (`InlineCache`, `ShapedLineCache`, `LayoutCache`, PDF `FontBook`).
//!
//! Anyone can craft inputs that collide under this hash. Use it for integer,
//! char and enum keys; for maps keyed by document text use std's randomly
//! seeded `HashMap`, and never treat an `FxHasher` result as proof that two
//! strings are equal.

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, BuildHasherDefault, Hasher};
use std::sync::OnceLock;

/// Fast multiplicative hasher (FxHash) with a SplitMix64 avalanche finalizer
/// so short integer and string cache keys distribute cleanly across all 64 bits.
#[derive(Default, Clone)]
pub(crate) struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517cc1b727220a95;

    /// A hasher that starts from a value picked at random once per run.
    ///
    /// Keys from it stay the same for the whole run, but text written in
    /// advance can't be tuned to make two of them collide, because the
    /// starting value isn't known until the app starts.
    pub(crate) fn seeded() -> Self {
        static SEED: OnceLock<u64> = OnceLock::new();
        let seed = *SEED.get_or_init(|| RandomState::new().hash_one(0u64));
        let mut hasher = Self::default();
        hasher.add_word(seed);
        hasher
    }

    #[inline]
    fn add_word(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let chunk = u64::from_ne_bytes(bytes[..8].try_into().unwrap());
            self.add_word(chunk);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let chunk = u32::from_ne_bytes(bytes[..4].try_into().unwrap());
            self.add_word(u64::from(chunk));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let chunk = u16::from_ne_bytes(bytes[..2].try_into().unwrap());
            self.add_word(u64::from(chunk));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add_word(u64::from(b));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add_word(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add_word(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add_word(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_word(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_word(i as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        let mut h = self.hash;
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58476d1ce4e5b9);
        h ^= h >> 27;
        h = h.wrapping_mul(0x94d049bb133111eb);
        h ^ (h >> 31)
    }
}

pub(crate) type FxBuildHasher = BuildHasherDefault<FxHasher>;
pub(crate) type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;
pub(crate) type FxHashSet<K> = HashSet<K, FxBuildHasher>;

/// Identity hasher for keys that are already well-avalanched 64-bit hashes.
///
/// Only for keys that hash as exactly one value, such as a `u64`. Every write
/// replaces the state instead of mixing into it, so a tuple or struct key
/// would keep only its last field and collide freely. Debug builds assert
/// that each hash sees a single write.
#[derive(Default, Clone)]
pub(crate) struct IdentityHasher {
    hash: u64,
    #[cfg(debug_assertions)]
    written: bool,
}

impl IdentityHasher {
    #[inline]
    fn set(&mut self, hash: u64) {
        #[cfg(debug_assertions)]
        {
            debug_assert!(
                !self.written,
                "IdentityHasher only supports keys that hash as a single value"
            );
            self.written = true;
        }
        self.hash = hash;
    }
}

impl Hasher for IdentityHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut fx = FxHasher::default();
        fx.write(bytes);
        self.set(fx.finish());
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.set(i);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

pub(crate) type IdentityHashMap<K, V> = HashMap<K, V, BuildHasherDefault<IdentityHasher>>;

#[cfg(test)]
mod tests {
    use super::{FxHasher, IdentityHashMap};
    use std::hash::Hasher;

    #[test]
    fn seeded_hasher_is_stable_within_a_run() {
        let hash = |word: u64| {
            let mut h = FxHasher::seeded();
            h.write_u64(word);
            h.finish()
        };
        assert_eq!(hash(7), hash(7));
        assert_ne!(hash(7), hash(8));
    }

    #[test]
    fn identity_map_works_with_u64_keys() {
        let mut map: IdentityHashMap<u64, &str> = IdentityHashMap::default();
        map.insert(7, "seven");
        map.insert(u64::MAX, "max");
        assert_eq!(map.get(&7), Some(&"seven"));
        assert_eq!(map.get(&u64::MAX), Some(&"max"));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "single value")]
    fn identity_hasher_rejects_multi_field_keys() {
        let mut map: IdentityHashMap<(u64, u64), ()> = IdentityHashMap::default();
        map.insert((1, 2), ());
    }
}
