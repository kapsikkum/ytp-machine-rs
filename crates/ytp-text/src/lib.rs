//! Text side of the generator, ported from the Python app: number words,
//! the pronunciation dictionary (CMUdict, embedded) and the tokeniser.
//!
//! No espeak-ng, no nltk: the dictionary is vendored in `data/`.

pub mod cmudict;
pub mod num2words;
pub mod phonemes;
pub mod tokenize;
pub mod translit;
pub mod userdict;

pub use phonemes::{
    canonical_phones, guess_phonemes, is_vowel, phoneme_count, phones_of, phones_of_arc,
    word_to_phonemes, word_to_phonemes_arc,
};
pub use tokenize::{
    clean_word, effective_fx, tokenize, tokenize_full, tokenize_marked, EffectiveFx, Fx,
    Lexicon, NoLexicon, Note, Token,
};
pub use translit::transliterate_text;
pub use userdict::{try_pronunciation, TryPronunciation, UserDict};

/// Characters Python's `\w` matches (str patterns): letters, digits, `_`.
#[inline]
pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Number of characters, as Python's `len` counts them.
#[inline]
pub fn clen(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.chars().count()
    }
}

/// `s[a:b]` by character index (Python slicing, clamped).
#[inline]
pub fn cslice(s: &str, a: usize, b: usize) -> &str {
    if a >= b {
        return "";
    }
    if s.is_ascii() {
        let len = s.len();
        let start = a.min(len);
        let end = b.min(len);
        return if start >= end { "" } else { &s[start..end] };
    }
    let mut it = s.char_indices().map(|(i, _)| i).chain(std::iter::once(s.len()));
    let start = it.clone().nth(a).unwrap_or(s.len());
    let end = it.nth(b).unwrap_or(s.len());
    if start >= end {
        ""
    } else {
        &s[start..end]
    }
}
