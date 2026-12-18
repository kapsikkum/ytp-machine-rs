//! Word -> ARPAbet phonemes: overrides, CMUdict, inflection/derivation rules,
//! compound splitting and a spelling-based guess. Ported from `app/phonemes.py`
//! (the splice planner built on top of it lives in `ytp-splice`).
//!
//! Per-corpus `pronunciations.csv` overrides apply while a
//! [`crate::userdict::Scope`] is active on the thread.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock, RwLock};

use regex::Regex;

use crate::cmudict::FnvBuildHasher;
use crate::{clen, cmudict, cslice, num2words, translit, userdict};

pub type Phones = Vec<String>;

#[inline]
pub fn is_vowel(phone: &str) -> bool {
    matches!(
        phone,
        "AA" | "AE" | "AH" | "AO" | "AW" | "AY" | "EH" | "ER" | "EY" | "IH" | "IY" | "OW" | "OY"
            | "UH" | "UW"
    )
}

#[inline]
fn lower_cow(s: &str) -> Cow<'_, str> {
    if s.is_ascii() {
        if s.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(s.to_ascii_lowercase())
        } else {
            Cow::Borrowed(s)
        }
    } else if s.chars().any(char::is_uppercase) {
        Cow::Owned(s.to_lowercase())
    } else {
        Cow::Borrowed(s)
    }
}

#[inline]
fn raw_to_phones(raw: &str) -> Phones {
    let n = raw.bytes().filter(|&b| b == b' ').count() + 1;
    let mut out = Vec::with_capacity(n);
    for p in raw.split(' ') {
        out.push(p.to_string());
    }
    out
}

/// Phoneme tables the Python module spells out in source.
pub struct Tables {
    pub overrides: HashMap<String, Phones>,
    pub spelled_out: HashSet<String>,
    pub said_as_word: HashMap<String, Phones>,
    pub letter_names: HashMap<char, Phones>,
    /// target word -> [(phoneme group, preferred source words)]
    pub recipes: HashMap<String, Vec<(Phones, Vec<String>)>>,
}

fn strings(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn map_of(v: &serde_json::Value) -> HashMap<String, Phones> {
    v.as_object()
        .map(|o| o.iter().map(|(k, v)| (k.clone(), strings(v))).collect())
        .unwrap_or_default()
}

pub fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../data/tables.json")).expect("tables.json");
        Tables {
            overrides: map_of(&v["overrides"]),
            spelled_out: strings(&v["spelled_out"]).into_iter().collect(),
            said_as_word: map_of(&v["said_as_word"]),
            letter_names: map_of(&v["letter_names"])
                .into_iter()
                .filter_map(|(k, v)| k.chars().next().map(|c| (c, v)))
                .collect(),
            recipes: v["recipes"]
                .as_object()
                .map(|o| {
                    o.iter()
                        .map(|(k, groups)| {
                            let g = groups
                                .as_array()
                                .map(|a| a.iter().map(|p| (strings(&p[0]), strings(&p[1]))).collect())
                                .unwrap_or_default();
                            (k.clone(), g)
                        })
                        .collect()
                })
                .unwrap_or_default(),
        }
    })
}

const CONTRACTION_ENDINGS: [&str; 6] = ["ve", "ll", "re", "d", "s", "m"];
const BRITISH_ENDINGS: [(&str, &str); 7] = [
    ("our", "or"),
    ("ise", "ize"),
    ("ised", "ized"),
    ("ising", "izing"),
    ("isation", "ization"),
    ("yse", "yze"),
    ("ogue", "og"),
];
const BRITISH_ANYWHERE: [(&str, &str); 9] = [
    ("our", "or"),
    ("ise", "ize"),
    ("isa", "iza"),
    ("yse", "yze"),
    ("ogue", "og"),
    ("aemi", "emi"),
    ("oeu", "eu"),
    ("tt", "t"),
    ("ll", "l"),
];

fn re_ending() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"([bcdfghjklmnpqrstvwxz])re(s?)$").unwrap())
}

#[inline]
fn dict(word: &str) -> Option<Phones> {
    cmudict::get_raw(word).map(raw_to_phones)
}

#[inline]
fn base_phones_raw(b: &str) -> Option<&'static str> {
    cmudict::get_raw(b)
}

pub(crate) fn letters_to_phones(letters: &str) -> Option<Phones> {
    let t = tables();
    let mut out = Vec::with_capacity(letters.len() * 2);
    for ch in letters.chars() {
        out.extend(t.letter_names.get(&ch)?.iter().cloned());
    }
    (!out.is_empty()).then_some(out)
}

/// Phonemes for digits spoken as a cardinal or ordinal number.
fn number_to_phones(digits: &str, ordinal: bool) -> Option<Phones> {
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let words = if ordinal {
        num2words::ordinal_str(digits)
    } else {
        num2words::cardinal_str(digits)
    };
    let t = tables();
    let mut out = Vec::new();
    for w in words {
        if let Some(p) = t.overrides.get(&w) {
            out.extend(p.iter().cloned());
        } else if let Some(raw) = cmudict::get_raw(&w) {
            for p in raw.split(' ') {
                out.push(p.to_string());
            }
        } else {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// `re.findall(r"[a-z]+|\d+", w)`
fn alnum_parts(w: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = Vec::new();
    let bytes = w.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_lowercase() {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_lowercase() {
                i += 1;
            }
            parts.push(&w[start..i]);
        } else if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            parts.push(&w[start..i]);
        } else {
            // Non-ASCII chars are skipped (matching `[a-z]+|\d+`).
            i += w[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    parts
}

/// ps5, v8, xr6, i30: letters read out (or as a word), digits as a number.
fn alphanumeric_phones(w: &str) -> Option<Phones> {
    let parts = alnum_parts(w);
    let is_digits = |p: &&str| p.bytes().all(|b| b.is_ascii_digit());
    if parts.is_empty() || !parts.iter().any(is_digits) || parts.iter().all(is_digits) {
        return None;
    }
    let mut out = Vec::new();
    for part in &parts {
        let got = if is_digits(part) {
            number_to_phones(part, false)
        } else {
            dict(part).or_else(|| letters_to_phones(part))
        }?;
        out.extend(got);
    }
    Some(out)
}

fn americanised(w: &str) -> Vec<String> {
    let has_brit = BRITISH_ANYWHERE.iter().any(|(b, _)| w.contains(b));
    let has_re = w.ends_with("re") || w.ends_with("res");
    if !has_brit && !has_re {
        return Vec::new();
    }
    let mut seen: HashSet<String> = HashSet::with_capacity(4);
    seen.insert(w.to_string());
    let mut out = Vec::new();
    if has_brit {
        for (british, american) in BRITISH_ANYWHERE {
            if w.contains(british) {
                let cand = w.replace(british, american);
                if seen.insert(cand.clone()) {
                    out.push(cand);
                }
            }
        }
    }
    if has_re {
        let cand = re_ending().replace(w, "${1}er${2}").into_owned();
        if seen.insert(cand.clone()) {
            out.push(cand);
        }
    }
    if has_brit {
        let mut both = w.to_string();
        for (british, american) in BRITISH_ANYWHERE {
            if both.contains(british) {
                both = both.replace(british, american);
            }
        }
        if has_re {
            both = re_ending().replace(&both, "${1}er${2}").into_owned();
        }
        if seen.insert(both.clone()) {
            out.push(both);
        }
    }
    out
}

fn direct_spelling_variants(w: &str) -> Option<Phones> {
    let n = clen(w);
    let mut buf = String::with_capacity(w.len() + 8);
    if n > 3 && w.ends_with("nt") {
        buf.clear();
        buf.push_str(cslice(w, 0, n - 1));
        buf.push_str("'t");
        if let Some(raw) = cmudict::get_raw(&buf) {
            return Some(raw_to_phones(raw));
        }
    }
    for suffix in CONTRACTION_ENDINGS {
        if n > suffix.len() && w.ends_with(suffix) {
            buf.clear();
            buf.push_str(cslice(w, 0, n - suffix.len()));
            buf.push('\'');
            buf.push_str(suffix);
            if let Some(raw) = cmudict::get_raw(&buf) {
                return Some(raw_to_phones(raw));
            }
        }
    }
    for (british, american) in BRITISH_ENDINGS {
        if n > british.len() + 1 && w.ends_with(british) {
            buf.clear();
            buf.push_str(cslice(w, 0, n - british.len()));
            buf.push_str(american);
            if let Some(raw) = cmudict::get_raw(&buf) {
                return Some(raw_to_phones(raw));
            }
        }
    }
    if n > 4 && w.ends_with("re") {
        let third = if w.is_ascii() {
            w.as_bytes()[n - 3] as char
        } else {
            w.chars().nth(n - 3).unwrap_or('a')
        };
        if !"aeiou".contains(third) {
            buf.clear();
            buf.push_str(cslice(w, 0, n - 2));
            buf.push_str("er");
            if let Some(raw) = cmudict::get_raw(&buf) {
                return Some(raw_to_phones(raw));
            }
        }
    }
    None
}

#[inline]
fn has_triple_run(w: &str) -> bool {
    let mut prev: Option<char> = None;
    let mut count = 0usize;
    for c in w.chars() {
        if prev == Some(c) {
            count += 1;
            if count >= 3 {
                return true;
            }
        } else {
            prev = Some(c);
            count = 1;
        }
    }
    false
}

/// `re.sub(r"(.)\1{2,}", repl, w)` with `repl` one or two copies of the char.
fn squash_runs(w: &str, keep: usize) -> String {
    let mut out = String::with_capacity(w.len());
    let mut chars = w.chars().peekable();
    while let Some(c) = chars.next() {
        let mut run = 1usize;
        while chars.peek() == Some(&c) {
            chars.next();
            run += 1;
        }
        let n = if run >= 3 { keep } else { run };
        for _ in 0..n {
            out.push(c);
        }
    }
    out
}

/// `re.fullmatch(r"(.{2,3}?)\1{1,}", w)`: the repeated syllable.
fn repeated_syllable(w: &str) -> Option<Cow<'_, str>> {
    if w.is_ascii() {
        let b = w.as_bytes();
        for unit in 2..=3 {
            if b.len() >= unit * 2 && b.len().is_multiple_of(unit) {
                let head = &b[..unit];
                if b.chunks(unit).all(|c| c == head) {
                    return Some(Cow::Borrowed(&w[..unit]));
                }
            }
        }
        return None;
    }
    let chars: Vec<char> = w.chars().collect();
    for unit in 2..=3 {
        if chars.len() >= unit * 2 && chars.len().is_multiple_of(unit) {
            let head = &chars[..unit];
            if chars.chunks(unit).all(|c| c == head) {
                return Some(Cow::Owned(head.iter().collect()));
            }
        }
    }
    None
}

fn ordinal_digits(w: &str) -> Option<&str> {
    for suf in ["st", "nd", "rd", "th"] {
        if let Some(d) = w.strip_suffix(suf) {
            if !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()) {
                return Some(d);
            }
        }
    }
    None
}

/// The corpus dictionary first (an explicit `=skip` ends the lookup), then
/// the override table or CMU with spelling variants and the special tables.
fn direct(w: &str) -> Option<Phones> {
    match userdict::active().as_deref().and_then(|d| d.get(w)) {
        Some(found) => found.clone().filter(|p| !p.is_empty()),
        None => direct_base(w),
    }
}

/// [`direct`] against a dictionary still being read (words defined above).
pub(crate) fn direct_with(w: &str, user: &HashMap<String, Option<Phones>>) -> Option<Phones> {
    match user.get(w) {
        Some(found) => found.clone().filter(|p| !p.is_empty()),
        None => direct_base(w),
    }
}

fn direct_base(w: &str) -> Option<Phones> {
    let t = tables();
    if let Some(p) = t.overrides.get(w) {
        return Some(p.clone());
    }
    if let Some(p) = dict(w) {
        return Some(p);
    }
    if let Some(p) = direct_spelling_variants(w) {
        return Some(p);
    }
    if let Some(p) = t.said_as_word.get(w) {
        return Some(p.clone());
    }
    if !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit()) {
        return number_to_phones(w, false);
    }
    if let Some(d) = ordinal_digits(w) {
        return number_to_phones(d, true);
    }
    if t.spelled_out.contains(w) {
        return letters_to_phones(w);
    }
    if has_triple_run(w) {
        for keep in [1, 2] {
            let squashed = squash_runs(w, keep);
            if squashed == w {
                continue;
            }
            if let Some(p) = t.overrides.get(&squashed).or_else(|| t.said_as_word.get(&squashed)) {
                return Some(p.clone());
            }
            if let Some(p) = dict(&squashed) {
                return Some(p);
            }
        }
    }
    if let Some(unit) = repeated_syllable(w) {
        if let Some(p) = dict(unit.as_ref()) {
            return Some(p);
        }
        if let Some(p) = t.said_as_word.get(unit.as_ref()) {
            return Some(p.clone());
        }
    }
    if w.bytes().any(|b| b.is_ascii_lowercase()) && w.bytes().any(|b| b.is_ascii_digit()) {
        return alphanumeric_phones(w);
    }
    None
}

const SUFFIX_PHONES: [(&str, &[&str]); 11] = [
    ("iest", &["IY", "AH", "S", "T"]),
    ("est", &["AH", "S", "T"]),
    ("ier", &["IY", "ER"]),
    ("iness", &["IY", "N", "AH", "S"]),
    ("ness", &["N", "AH", "S"]),
    ("ily", &["AH", "L", "IY"]),
    ("ly", &["L", "IY"]),
    ("able", &["AH", "B", "AH", "L"]),
    ("ible", &["AH", "B", "AH", "L"]),
    ("ish", &["IH", "SH"]),
    ("y", &["IY"]),
];

const DOUBLE: &str = "bdfglmnprstz";

const PREFIX_PHONES: [(&str, &[&str]); 7] = [
    ("un", &["AH", "N"]),
    ("re", &["R", "IY"]),
    ("over", &["OW", "V", "ER"]),
    ("under", &["AH", "N", "D", "ER"]),
    ("non", &["N", "AA", "N"]),
    ("mis", &["M", "IH", "S"]),
    ("pre", &["P", "R", "IY"]),
];

fn s(v: &[&str]) -> Phones {
    v.iter().map(|x| x.to_string()).collect()
}

fn voiced_ending(phones: &[String]) -> Phones {
    let last = phones.last().map(String::as_str).unwrap_or("");
    if last == "T" || last == "D" {
        return s(&["AH", "D"]);
    }
    if ["P", "K", "F", "S", "SH", "CH", "TH"].contains(&last) {
        s(&["T"])
    } else {
        s(&["D"])
    }
}

#[inline]
fn ends_double_consonant(stem: &str) -> Option<&str> {
    if stem.is_ascii() {
        let b = stem.as_bytes();
        let m = b.len();
        if m > 2 && b[m - 1] == b[m - 2] && DOUBLE.as_bytes().contains(&b[m - 1]) {
            return Some(&stem[..m - 1]);
        }
        return None;
    }
    let mut it = stem.chars().rev();
    let last = it.next()?;
    let prev = it.next()?;
    let m = stem.chars().count();
    if m > 2 && last == prev && DOUBLE.contains(last) {
        Some(cslice(stem, 0, m - 1))
    } else {
        None
    }
}

fn suffixed(w: &str) -> Option<Phones> {
    let n = clen(w);
    for suffix in ["ed", "ing"] {
        if n > suffix.len() + 2 && w.ends_with(suffix) {
            let stem = cslice(w, 0, n - suffix.len());
            if let Some(trimmed) = ends_double_consonant(stem) {
                if let Some(mut got) = direct(trimmed) {
                    if suffix == "ing" {
                        got.extend(s(&["IH", "NG"]));
                    } else {
                        let e = voiced_ending(&got);
                        got.extend(e);
                    }
                    return Some(got);
                }
            }
        }
    }
    let mut buf = String::with_capacity(w.len() + 2);
    for (suffix, phones) in SUFFIX_PHONES {
        if n <= suffix.len() + 2 || !w.ends_with(suffix) {
            continue;
        }
        let stem = cslice(w, 0, n - suffix.len());
        let try_append = |mut got: Phones| -> Phones {
            if phones[0] == "IY" && got.last().map(String::as_str) == Some("IY") {
                got.extend(s(&phones[1..]));
            } else {
                got.extend(s(phones));
            }
            got
        };
        if let Some(got) = direct(stem) {
            return Some(try_append(got));
        }
        buf.clear();
        buf.push_str(stem);
        buf.push('e');
        if let Some(got) = direct(&buf) {
            return Some(try_append(got));
        }
        if let Some(trimmed) = ends_double_consonant(stem) {
            if let Some(got) = direct(trimmed) {
                return Some(try_append(got));
            }
        }
        if let Some(base) = stem.strip_suffix('i') {
            buf.clear();
            buf.push_str(base);
            buf.push('y');
            if let Some(got) = direct(&buf) {
                return Some(try_append(got));
            }
        }
    }
    None
}

fn resolve_simple(w: &str) -> Option<Phones> {
    if let Some(r) = direct(w) {
        return Some(r);
    }
    let n = clen(w);
    let s_after = |last: &str| -> &'static str {
        if ["P", "T", "K", "F", "TH"].contains(&last) {
            "S"
        } else {
            "Z"
        }
    };
    if n > 3 && w.ends_with('s') {
        if w.ends_with("es") {
            if let Some(raw) = base_phones_raw(cslice(w, 0, n - 2)) {
                let mut bp = raw_to_phones(raw);
                let last = bp.last().map(String::as_str).unwrap_or("");
                if ["S", "Z", "SH", "ZH", "CH", "JH"].contains(&last) {
                    bp.extend(s(&["IH", "Z"]));
                } else {
                    bp.push(s_after(last).to_string());
                }
                return Some(bp);
            }
        }
        if let Some(raw) = base_phones_raw(cslice(w, 0, n - 1)) {
            let mut bp = raw_to_phones(raw);
            let last = bp.last().map(String::as_str).unwrap_or("");
            bp.push(s_after(last).to_string());
            return Some(bp);
        }
    }
    let mut buf = String::with_capacity(w.len() + 2);
    if n > 4 && w.ends_with("ing") {
        let stem = cslice(w, 0, n - 3);
        let raw = base_phones_raw(stem).or_else(|| {
            buf.clear();
            buf.push_str(stem);
            buf.push('e');
            base_phones_raw(&buf)
        });
        if let Some(raw) = raw {
            let mut bp = raw_to_phones(raw);
            bp.extend(s(&["IH", "NG"]));
            return Some(bp);
        }
    }
    if n > 3 && w.ends_with("ed") {
        let stem = cslice(w, 0, n - 2);
        let raw = base_phones_raw(stem)
            .or_else(|| {
                buf.clear();
                buf.push_str(stem);
                buf.push('e');
                base_phones_raw(&buf)
            })
            .or_else(|| base_phones_raw(cslice(w, 0, n - 1)));
        if let Some(raw) = raw {
            let mut bp = raw_to_phones(raw);
            let last = bp.last().map(String::as_str).unwrap_or("");
            if last == "T" || last == "D" {
                bp.extend(s(&["IH", "D"]));
            } else if ["P", "K", "F", "S", "SH", "CH", "TH"].contains(&last) {
                bp.push("T".into());
            } else {
                bp.push("D".into());
            }
            return Some(bp);
        }
    }
    None
}

fn compute_lower(w: &str) -> Option<Phones> {
    if let Some(r) = resolve_simple(w) {
        return Some(r);
    }
    if translit::has_non_ascii(w) {
        let rom = translit::transliterate_text(w);
        let mut out = Vec::new();
        for part in rom.split(|c: char| c.is_whitespace() || c == '-') {
            let ascii: String = part
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '\'')
                .collect::<String>()
                .to_ascii_lowercase();
            if ascii.is_empty() || translit::has_non_ascii(&ascii) {
                continue;
            }
            if let Some(p) = compute_lower(&ascii).or_else(|| guess_phonemes(&ascii)) {
                out.extend(p);
            }
        }
        return (!out.is_empty()).then_some(out);
    }
    for cand in americanised(w) {
        if let Some(r) = resolve_simple(&cand) {
            return Some(r);
        }
    }
    if let Some(r) = suffixed(w) {
        return Some(r);
    }
    let n = clen(w);
    for (prefix, phones) in PREFIX_PHONES {
        if n > prefix.len() + 2 && w.starts_with(prefix) {
            let rest = cslice(w, prefix.len(), n);
            if let Some(got) = resolve_simple(rest).or_else(|| suffixed(rest)) {
                let mut out = Vec::with_capacity(phones.len() + got.len());
                out.extend(phones.iter().map(|x| (*x).to_string()));
                out.extend(got);
                return Some(out);
            }
        }
    }
    // Compound: the longest first half that is a word with a word after it.
    let mut i = n as i64 - 2;
    while i > 1 {
        let iu = i as usize;
        if let Some(mut a) = direct(cslice(w, 0, iu)) {
            if let Some(b) = direct(cslice(w, iu, n)) {
                a.extend(b);
                return Some(a);
            }
        }
        i -= 1;
    }
    None
}

/// Cached `Arc<Vec<String>>` ARPAbet phonemes (no stress digits) for `word`, or `None`.
///
/// Avoids cloning the phoneme vector on cache hits and avoids lowercasing
/// allocations when `word` is already lowercase.
pub fn word_to_phonemes_arc(word: &str) -> Option<Arc<Vec<String>>> {
    let key = lower_cow(word);
    if let Some(dict) = userdict::active() {
        if let Some(hit) = dict.memo.lock().unwrap().get(key.as_ref()) {
            return hit.clone();
        }
        let got = compute_lower(key.as_ref()).map(Arc::new);
        dict.memo.lock().unwrap().insert(key.into_owned(), got.clone());
        return got;
    }
    type PhoneCache = HashMap<String, Option<Arc<Phones>>, FnvBuildHasher>;
    static CACHE: OnceLock<RwLock<PhoneCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| RwLock::new(HashMap::with_hasher(FnvBuildHasher::default())));
    if let Some(hit) = cache.read().unwrap().get(key.as_ref()) {
        return hit.clone();
    }
    let got = compute_lower(key.as_ref()).map(Arc::new);
    let mut c = cache.write().unwrap();
    if c.len() > 100_000 {
        c.clear();
    }
    c.insert(key.into_owned(), got.clone());
    got
}

/// ARPAbet phonemes (no stress digits) for `word`, or `None`.
pub fn word_to_phonemes(word: &str) -> Option<Phones> {
    word_to_phonemes_arc(word).map(|a| (*a).clone())
}

/// Phoneme count for `word` without cloning the phoneme list on cache hits.
#[inline]
pub fn phoneme_count(word: &str) -> Option<usize> {
    word_to_phonemes_arc(word).map(|a| a.len())
}

const SPELL: &[(&str, &[&str])] = &[
    ("sch", &["SH"]),
    ("tch", &["CH"]),
    ("igh", &["AY"]),
    ("ough", &["AH", "F"]),
    ("ch", &["CH"]),
    ("sh", &["SH"]),
    ("th", &["TH"]),
    ("ph", &["F"]),
    ("ck", &["K"]),
    ("ng", &["NG"]),
    ("qu", &["K", "W"]),
    ("wh", &["W"]),
    ("gh", &["G"]),
    ("kn", &["N"]),
    ("wr", &["R"]),
    ("ps", &["S"]),
    ("ee", &["IY"]),
    ("ea", &["IY"]),
    ("oo", &["UW"]),
    ("ou", &["AW"]),
    ("ow", &["AW"]),
    ("ai", &["EY"]),
    ("ay", &["EY"]),
    ("oi", &["OY"]),
    ("oy", &["OY"]),
    ("au", &["AO"]),
    ("aw", &["AO"]),
    ("ei", &["EY"]),
    ("ie", &["IY"]),
    ("ue", &["UW"]),
    ("ar", &["AA", "R"]),
    ("er", &["ER"]),
    ("ir", &["ER"]),
    ("ur", &["ER"]),
    ("or", &["AO", "R"]),
    ("a", &["AE"]),
    ("b", &["B"]),
    ("c", &["K"]),
    ("d", &["D"]),
    ("e", &["EH"]),
    ("f", &["F"]),
    ("g", &["G"]),
    ("h", &["HH"]),
    ("i", &["IH"]),
    ("j", &["JH"]),
    ("k", &["K"]),
    ("l", &["L"]),
    ("m", &["M"]),
    ("n", &["N"]),
    ("o", &["AA"]),
    ("p", &["P"]),
    ("q", &["K"]),
    ("r", &["R"]),
    ("s", &["S"]),
    ("t", &["T"]),
    ("u", &["AH"]),
    ("v", &["V"]),
    ("w", &["W"]),
    ("x", &["K", "S"]),
    ("y", &["IY"]),
    ("z", &["Z"]),
];

/// A pronunciation for a word nothing in the dictionary covers: real chunks
/// first, then letter clusters.
pub fn guess_phonemes(word: &str) -> Option<Phones> {
    let source: Cow<'_, str> = if translit::has_non_ascii(word) {
        Cow::Owned(translit::transliterate_text(word))
    } else {
        Cow::Borrowed(word)
    };
    let w: String = if source.is_ascii() {
        source
            .bytes()
            .filter(|b| b.is_ascii_alphabetic())
            .map(|b| b.to_ascii_lowercase() as char)
            .collect()
    } else {
        source
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_lowercase())
            .collect()
    };
    if w.is_empty() {
        return None;
    }
    let n = w.len();
    let mut out: Phones = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        let mut chunk: Option<(Phones, usize)> = None;
        let mut j = n;
        while j > i + 2 {
            if let Some(got) = direct(&w[i..j]) {
                chunk = Some((got, j));
                break;
            }
            j -= 1;
        }
        if let Some((got, j)) = chunk {
            out.extend(got);
            i = j;
            continue;
        }
        match SPELL.iter().find(|(cluster, _)| w[i..].starts_with(cluster)) {
            Some((cluster, phones)) => {
                out.extend(s(phones));
                i += cluster.len();
            }
            None => i += 1,
        }
    }
    (!out.is_empty()).then_some(out)
}

/// ZH has no corpus coverage: SH stands in for it.
#[inline]
pub fn equiv(p: &str) -> &str {
    if p == "ZH" {
        "SH"
    } else {
        p
    }
}

fn equiv_arc(raw: Arc<Vec<String>>) -> Arc<Vec<String>> {
    if raw.iter().any(|p| p == "ZH") {
        Arc::new(raw.iter().map(|p| equiv(p).to_string()).collect())
    } else {
        raw
    }
}

/// Shared canonical phonemes for a source word (`ZH` -> `SH`), zero-alloc on hit.
pub fn phones_of_arc(word: &str) -> Option<Arc<Vec<String>>> {
    word_to_phonemes_arc(word).map(equiv_arc)
}

/// What the splicer believes a source word contains.
pub fn phones_of(word: &str) -> Option<Phones> {
    phones_of_arc(word).map(|a| (*a).clone())
}

/// The phonemes a splice aims at after ZH->SH; `loose` guesses for unknown words.
pub fn canonical_phones(word: &str, strict: bool) -> Option<Phones> {
    if let Some(raw) = word_to_phonemes_arc(word) {
        return Some((*equiv_arc(raw)).clone());
    }
    if strict {
        return None;
    }
    guess_phonemes(word).map(|r| {
        if r.iter().any(|p| p == "ZH") {
            r.iter().map(|p| equiv(p).to_string()).collect()
        } else {
            r
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn big_scale_numbers_have_phonemes() {
        assert_eq!(
            word_to_phonemes("0th"),
            Some(vec![
                "Z".into(),
                "IH".into(),
                "R".into(),
                "OW".into(),
                "TH".into()
            ])
        );
        assert!(word_to_phonemes("1000000000000000").is_some());
        let vig = format!("1{}", "0".repeat(63));
        assert!(word_to_phonemes(&vig).is_some());
        assert!(word_to_phonemes(&format!("{vig}th")).is_some());
        for w in [
            "quadrillion",
            "quadrillionth",
            "decillion",
            "decillionth",
            "vigintillion",
            "vigintillionth",
            "trillionth",
            "octillionth",
        ] {
            assert!(word_to_phonemes(w).is_some(), "missing phonemes for {w}");
        }
    }

    #[test]
    fn non_ascii_g2p_resolves() {
        assert!(word_to_phonemes("こんにちは").is_some());
        assert!(word_to_phonemes("שלום").is_some());
        assert!(word_to_phonemes("schön").is_some());
        assert!(guess_phonemes("こんにちは").is_some());
        assert!(guess_phonemes("שלום").is_some());
    }
}
