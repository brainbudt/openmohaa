//! Sound registration and MPEG metadata shared by the engine audio entry points.
use hashbrown::HashMap;
use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
};

pub mod mixer;
pub mod mp3;
pub mod wav;

pub static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);
pub static MP3_CACHE: LazyLock<Mutex<mp3::Cache>> = LazyLock::new(Mutex::default);

pub fn normalize(name: &[u8], out: &mut [u8]) -> bool {
    if name.len() >= out.len() {
        return false;
    }
    for (dst, src) in out.iter_mut().zip(name) {
        *dst = src.to_ascii_lowercase();
    }
    out[name.len()] = 0;
    true
}

#[derive(Default)]
pub struct Registry {
    slots: HashMap<Box<[u8]>, i32>,
    // Legacy handles use the first hole, even when slots were freed out of order.
    // Only nonempty words are indexed, so finding a hole never scans the array.
    free: BTreeMap<i32, u64>,
}

impl Registry {
    pub fn contains(&self, name: &[u8]) -> bool {
        if name.is_empty() {
            return !self.free.is_empty(); // strcmp also matched cleared C slots.
        }
        self.slots.contains_key(name)
    }

    pub fn acquire(&mut self, name: &[u8], limit: i32) -> Option<(i32, bool)> {
        if let Some(&slot) = self.slots.get(name) {
            return Some((slot, false));
        }
        if name.is_empty() || self.slots.len() >= usize::try_from(limit).ok()? {
            return None;
        }
        let slot = if let Some(mut word) = self.free.first_entry() {
            let bit = word.get().trailing_zeros();
            let slot = *word.key() * 64 + bit as i32;
            *word.get_mut() &= !(1_u64 << bit);
            if *word.get() == 0 {
                word.remove();
            }
            slot
        } else {
            self.slots.len() as i32
        };
        self.slots.insert(name.into(), slot);
        Some((slot, true))
    }

    pub fn evict(&mut self, name: &[u8], sequence: i32, current: i32) -> bool {
        if sequence == 0 || sequence == current {
            return false;
        }
        if let Some(slot) = self.slots.remove(name) {
            *self.free.entry(slot / 64).or_default() |= 1_u64 << (slot % 64);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_normalizes_only_ascii_case() {
        let mut out = [0xff; 9];
        assert!(normalize(b"A\\/B.\xff", &mut out));
        assert_eq!(&out[..7], b"a\\/b.\xff\0");
        assert!(!normalize(b"123", &mut out[..3]));
        assert!(normalize(b"", &mut out[..1]));
        assert_eq!(out[0], 0);
    }

    #[test]
    fn handles_survive_registration_and_reuse_lowest_hole() {
        let mut r = Registry::default();
        for (i, name) in [b"***DEFAULT***".as_slice(), b"a", b"b", b"c"]
            .into_iter()
            .enumerate()
        {
            assert_eq!(r.acquire(name, 4), Some((i as i32, true)));
        }
        assert!(!r.contains(b"***default***"));
        assert_eq!(r.acquire(b"b", 4), Some((2, false)));
        assert_eq!(r.acquire(b"d", 4), None);
        assert!(!r.evict(b"***DEFAULT***", 2, 2));
        assert!(!r.evict(b"b", 0, 2));
        assert!(r.evict(b"c", -1, 2));
        assert!(r.evict(b"a", 1, 2));
        assert!(!r.evict(b"a", 1, 2));
        assert!(r.contains(b""));
        assert!(!r.contains(b"a"));
        assert_eq!(r.acquire(b"d", 4), Some((1, true)));
        assert_eq!(r.acquire(b"a", 4), Some((3, true)));
        assert!(!r.contains(b""));
    }
    #[test]
    fn reuses_holes_across_bitmap_words_at_full_capacity() {
        let mut r = Registry::default();
        let limit = 1400;
        for i in 0..limit {
            assert_eq!(r.acquire(i.to_string().as_bytes(), limit), Some((i, true)));
        }
        for i in [1399, 65, 63, 64, 0] {
            assert!(r.evict(i.to_string().as_bytes(), 1, 2));
        }
        for i in [0, 63, 64, 65, 1399] {
            assert_eq!(
                r.acquire(format!("new{i}").as_bytes(), limit),
                Some((i, true))
            );
        }
        assert_eq!(r.acquire(b"over capacity", limit), None);
    }
}
