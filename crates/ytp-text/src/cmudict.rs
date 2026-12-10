//! The Carnegie Mellon Pronouncing Dictionary, embedded in the binary.
//! First pronunciation of each word, stress removed (see `data/LICENSE-cmudict.txt`).

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::OnceLock;

static RAW: &str = include_str!("../data/cmudict.txt");

#[derive(Default)]
pub struct FnvHasher(u64);

impl Hasher for FnvHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0 ^ 0xcbf2_9ce4_8422_2325
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0 ^ 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = h ^ 0xcbf2_9ce4_8422_2325;
    }
}

pub type FnvBuildHasher = BuildHasherDefault<FnvHasher>;

/// Parse the embedded CMUdict into a fresh hash map.
pub fn build_table() -> HashMap<&'static str, &'static str, FnvBuildHasher> {
    let mut m = HashMap::with_capacity_and_hasher(130_000, FnvBuildHasher::default());
    for line in RAW.lines() {
        if let Some((word, phones)) = line.split_once('\t') {
            m.insert(word, phones);
        }
    }
    m
}

fn table() -> &'static HashMap<&'static str, &'static str, FnvBuildHasher> {
    static T: OnceLock<HashMap<&'static str, &'static str, FnvBuildHasher>> = OnceLock::new();
    T.get_or_init(build_table)
}

/// Is `word` (lower case) in the dictionary?
#[inline]
pub fn contains(word: &str) -> bool {
    table().contains_key(word)
}

/// Raw space-separated phonemes of `word` (lower case), without allocating.
#[inline]
pub fn get_raw(word: &str) -> Option<&'static str> {
    table().get(word).copied()
}

/// The (primary) pronunciation of `word` (lower case).
pub fn get(word: &str) -> Option<Vec<String>> {
    let raw = get_raw(word)?;
    let n = raw.bytes().filter(|&b| b == b' ').count() + 1;
    let mut out = Vec::with_capacity(n);
    for p in raw.split(' ') {
        out.push(p.to_string());
    }
    Some(out)
}

pub fn len() -> usize {
    table().len()
}

pub fn is_empty() -> bool {
    table().is_empty()
}
