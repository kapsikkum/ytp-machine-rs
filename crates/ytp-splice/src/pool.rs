//! The lookup structures one corpus is read into (`_pool` in
//! `app/generate.py`): clips by word, in spoken order per source, word
//! positions for phrase runs, source quality, idle footage, noises, votes, and
//! an inverted phoneme/bigram index for fast splice search and editor queries.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use indexmap::IndexMap;
use serde_json::Value;
use ytp_corpus::data::{resolve_in, ClipRow, CorpusData, TONE_FEATURES};
use ytp_text::phonemes::equiv;

use crate::model::{Clip, Tone};
use crate::recipe;
use crate::resolve::MAX_RUN_GAP;

pub const MIN_DUR: f64 = 0.05;
pub const IDLE_MIN_GAP: f64 = 0.45;

pub(crate) const FUNCTION_WORDS: &[&str] = &[
    "a", "an", "the", "to", "of", "and", "is", "it", "in", "on", "or", "as", "at", "but", "for",
    "so", "if", "by", "be", "he", "we", "do", "my", "me", "you", "your", "his", "her", "i", "am",
    "are", "was", "that", "this", "with", "they", "them", "then", "than",
];

#[inline]
pub(crate) fn is_function_word(word: &str) -> bool {
    FUNCTION_WORDS
        .iter()
        .any(|f| f.eq_ignore_ascii_case(word))
}

#[derive(Debug, Clone)]
pub struct IdleRegion {
    pub source_file: String,
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone)]
pub struct PhoneOccurrence {
    pub word: String,
    pub phones: Arc<Vec<String>>,
    pub clips: Arc<Vec<usize>>,
    pub pos: usize,
}

#[derive(Debug, Clone, Default)]
pub struct PhoneIndex {
    pub(crate) sig: (usize, usize, usize),
    pub by_phone: HashMap<String, Vec<PhoneOccurrence>>,
    pub by_phone_seq: HashMap<(String, String), Vec<PhoneOccurrence>>,
    pub half_index: HashMap<String, Vec<PhoneOccurrence>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpliceSource {
    pub word: String,
    pub pos: usize,
    pub phones: Arc<Vec<String>>,
    pub clips: usize,
    pub cuts: usize,
    pub after_vowel: bool,
    pub function_word: bool,
    pub longest: f64,
    pub clip_indices: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestContinuation {
    pub word: String,
    pub sources: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestWord {
    pub word: String,
    pub clips: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SuggestResult {
    pub continuations: Vec<SuggestContinuation>,
    pub matched_len: usize,
    pub words: Vec<SuggestWord>,
}

#[derive(Debug, Default)]
pub struct Pool {
    pub slug: String,
    pub clips: Vec<Clip>,
    /// Word -> clips usable on their own (>= `MIN_DUR`), in corpus order.
    pub by_word: IndexMap<String, Vec<usize>>,
    /// Source id -> clips in spoken order.
    pub ordered_by_source: IndexMap<i64, Vec<usize>>,
    /// Word -> `(source id, index in that source's order)`.
    pub word_positions: HashMap<String, Vec<(i64, usize)>>,
    pub source_quality: HashMap<i64, f64>,
    pub idle: Vec<IdleRegion>,
    pub noises: Vec<usize>,
    pub noise_by_word: IndexMap<String, Vec<usize>>,
    /// `(word, clip id)` -> net votes.
    pub splice_scores: HashMap<String, HashMap<i64, i64>>,
    pub boundary_reports: HashMap<i64, i64>,
    pub titles: HashMap<i64, String>,
    pub settings: HashMap<String, String>,
    pub alignments: HashMap<i64, Vec<(char, f64, f64)>>,
    /// This corpus's pronunciations.csv (and the shared one), if any rows.
    pub pron: Option<Arc<ytp_text::UserDict>>,
    /// Saved splice recipes by word (splice_recipes).
    pub recipes: HashMap<String, Vec<recipe::Group>>,
    phone_cache: RwLock<Option<Arc<PhoneIndex>>>,
}

fn parse_phones(raw: &Option<String>) -> Option<Vec<(String, f64, f64)>> {
    let v: Value = serde_json::from_str(raw.as_deref()?).ok()?;
    let out: Option<Vec<_>> = v
        .as_array()?
        .iter()
        .map(|p| {
            Some((
                p.get(0)?.as_str()?.to_string(),
                p.get(1)?.as_f64()?,
                p.get(2)?.as_f64()?,
            ))
        })
        .collect();
    out.filter(|o| !o.is_empty())
}

fn scaled(feature: usize, v: f64) -> f64 {
    if TONE_FEATURES[feature] == "pace" {
        v.max(1e-3).ln()
    } else {
        v
    }
}

fn load_tone(data: &CorpusData) -> HashMap<i64, Tone> {
    let stats: Option<Value> = data
        .settings
        .get("tone_stats")
        .and_then(|s| serde_json::from_str(s).ok());
    let (Some(stats), false) = (stats, data.tone.is_empty()) else {
        return HashMap::new();
    };
    data.tone
        .iter()
        .map(|row| {
            let mut z = [None; 7];
            for (i, f) in TONE_FEATURES.iter().enumerate() {
                let (mean, sd) = (
                    stats[f][0].as_f64().unwrap_or(0.0),
                    stats[f][1].as_f64().unwrap_or(1.0),
                );
                z[i] = row.features[i].map(|v| ((scaled(i, v) - mean) / sd).clamp(-3.0, 3.0));
            }
            (row.clip_id, Tone { z, cat: row.category })
        })
        .collect()
}

fn normalize_phone_query(phones: &[&str]) -> Vec<String> {
    let mut out = Vec::with_capacity(phones.len());
    for raw in phones {
        for part in raw.split(|c: char| c.is_whitespace() || c == ',') {
            let trimmed = part.trim().trim_end_matches(|c: char| c.is_ascii_digit());
            if trimmed.is_empty() {
                continue;
            }
            let upper = trimmed.to_ascii_uppercase();
            out.push(equiv(&upper).to_string());
        }
    }
    out
}

impl Pool {
    /// Phoneme lookups on this thread use this corpus's pronunciations until
    /// the guard drops.
    pub fn scope(&self) -> ytp_text::userdict::Scope {
        ytp_text::userdict::scope(self.pron.as_ref())
    }

    pub fn splice_mode(&self) -> &str {
        match self.settings.get("splice_mode").map(|s| s.to_lowercase()) {
            Some(m) if m == "loose" => "loose",
            Some(m) if m == "desperate" => "desperate",
            _ => "strict",
        }
    }

    pub fn max_units(&self) -> usize {
        self.settings
            .get("max_units")
            .filter(|s| !s.is_empty())
            .and_then(|s| s.trim().parse::<i64>().ok())
            .map_or(8, |n| n.clamp(2, 24) as usize)
    }

    #[inline]
    fn phone_sig(&self) -> (usize, usize, usize) {
        (
            self.pron.as_ref().map_or(0, |p| Arc::as_ptr(p) as usize),
            self.by_word.len(),
            self.clips.len(),
        )
    }

    fn build_phone_index(&self, sig: (usize, usize, usize)) -> PhoneIndex {
        let _scope = self.scope();
        let mut by_phone: HashMap<String, Vec<PhoneOccurrence>> =
            HashMap::with_capacity(48);
        let mut by_phone_seq: HashMap<(String, String), Vec<PhoneOccurrence>> =
            HashMap::with_capacity(self.by_word.len().min(1600));
        let mut half_index: HashMap<String, Vec<PhoneOccurrence>> =
            HashMap::with_capacity(4);

        for (word, clips) in &self.by_word {
            let Some(cphones) = ytp_text::phones_of_arc(word) else {
                continue;
            };
            let clips_arc = Arc::new(clips.clone());
            for pos in 0..cphones.len() {
                let occ = PhoneOccurrence {
                    word: word.clone(),
                    phones: Arc::clone(&cphones),
                    clips: Arc::clone(&clips_arc),
                    pos,
                };
                if matches!(cphones[pos].as_str(), "CH" | "JH") {
                    half_index
                        .entry("SH".to_string())
                        .or_default()
                        .push(occ.clone());
                }
                if pos + 1 < cphones.len() {
                    by_phone_seq
                        .entry((cphones[pos].clone(), cphones[pos + 1].clone()))
                        .or_default()
                        .push(occ.clone());
                }
                by_phone
                    .entry(cphones[pos].clone())
                    .or_default()
                    .push(occ);
            }
        }

        PhoneIndex {
            sig,
            by_phone,
            by_phone_seq,
            half_index,
        }
    }

    /// Cached inverted index (`by_phone`, `by_phone_seq`, `half_index`), rebuilt
    /// automatically if `pron`, `by_word`, or `clips` changed.
    pub fn phone_index(&self) -> Arc<PhoneIndex> {
        let sig = self.phone_sig();
        if let Some(hit) = self.phone_cache.read().unwrap().as_ref() {
            if hit.sig == sig {
                return Arc::clone(hit);
            }
        }
        let mut w = self.phone_cache.write().unwrap();
        if let Some(hit) = w.as_ref() {
            if hit.sig == sig {
                return Arc::clone(hit);
            }
        }
        let built = Arc::new(self.build_phone_index(sig));
        *w = Some(Arc::clone(&built));
        built
    }

    /// Build the pool the way `_pool` does, from a corpus read into memory.
    pub fn build(data: &CorpusData) -> Self {
        let est_words = (data.clips.len() / 3).max(16);
        let mut pool = Pool {
            slug: data.name.clone(),
            clips: Vec::with_capacity(data.clips.len() + data.noises.len()),
            by_word: IndexMap::with_capacity(est_words),
            word_positions: HashMap::with_capacity(est_words),
            noise_by_word: IndexMap::with_capacity(data.noises.len().min(64)),
            titles: data.titles.clone(),
            settings: data.settings.clone(),
            splice_scores: {
                let mut m: HashMap<String, HashMap<i64, i64>> = HashMap::new();
                for (w, c, s) in &data.ratings {
                    m.entry(w.clone()).or_default().insert(*c, *s);
                }
                m
            },
            boundary_reports: data.boundary_reports.iter().copied().collect(),
            ..Default::default()
        };
        if data.pronunciations.is_some() || data.shared_pronunciations.is_some() {
            let dict = ytp_text::UserDict::from_csv(
                data.shared_pronunciations.as_deref(),
                data.pronunciations.as_deref(),
            );
            for (origin, word, value) in &dict.rejected {
                tracing::warn!(corpus = %data.name, ?origin, %word, %value, "pronunciations.csv: could not make sense of the value (use ARPAbet, words that sound right, =letters or =skip)");
            }
            pool.pron = (!dict.is_empty()).then(|| Arc::new(dict));
        }
        let _pronunciations = pool.scope();
        for (word, json) in &data.recipes {
            match recipe::parse(json) {
                Some(groups) => {
                    pool.recipes.insert(word.clone(), groups);
                }
                None => tracing::warn!(corpus = %data.name, %word, "unreadable splice recipe"),
            }
        }
        for (id, raw) in &data.alignments {
            if let Ok(Value::Array(a)) = serde_json::from_str::<Value>(raw) {
                let al: Vec<(char, f64, f64)> = a
                    .iter()
                    .filter_map(|e| {
                        Some((
                            e.get(0)?.as_str()?.chars().next()?,
                            e.get(1)?.as_f64()?,
                            e.get(2)?.as_f64()?,
                        ))
                    })
                    .collect();
                if !al.is_empty() {
                    pool.alignments.insert(*id, al);
                }
            }
        }
        let tone = load_tone(data);
        let mk = |r: &ClipRow| -> Option<Clip> {
            let source_file = resolve_in(&data.dir, &r.source_file)?;
            Some(Clip {
                id: Some(r.id),
                source_id: r.source_id,
                word: r.word.clone(),
                start_time: r.start_time,
                end_time: r.end_time,
                source_file: source_file.to_string_lossy().into_owned(),
                prev_end: None,
                next_start: None,
                bleed_risk: false,
                edited: r.edited,
                tone: tone.get(&r.id).cloned(),
                phones: parse_phones(&r.phones),
            })
        };

        let mut src_total: HashMap<i64, usize> = HashMap::new();
        let mut src_good: HashMap<i64, usize> = HashMap::new();
        for r in &data.clips {
            let Some(clip) = mk(r) else {
                tracing::warn!(corpus = %data.name, path = %r.source_file, "clip outside the corpus ignored");
                continue;
            };
            *src_total.entry(clip.source_id).or_default() += 1;
            if clip.duration() >= MIN_DUR {
                *src_good.entry(clip.source_id).or_default() += 1;
            }
            if clip.duration() > 0.0 {
                let sid = clip.source_id;
                pool.clips.push(clip);
                pool.ordered_by_source
                    .entry(sid)
                    .or_default()
                    .push(pool.clips.len() - 1);
            }
        }
        pool.link_neighbours();
        pool.source_quality = src_total
            .iter()
            .map(|(s, t)| (*s, *src_good.get(s).unwrap_or(&0) as f64 / *t as f64))
            .collect();

        for r in &data.noises {
            let Some(mut c) = mk(r) else { continue };
            c.prev_end = Some(c.start_time);
            c.next_start = Some(c.end_time);
            c.tone = None;
            c.phones = None;
            let word = c.word.clone();
            pool.clips.push(c);
            let idx = pool.clips.len() - 1;
            pool.noises.push(idx);
            pool.noise_by_word.entry(word).or_default().push(idx);
        }
        let _ = pool.phone_index();
        pool
    }

    /// Neighbour times, bleed risk, word positions, usable-by-word index and
    /// idle regions, from `ordered_by_source`.
    fn link_neighbours(&mut self) {
        let sources: Vec<(i64, Vec<usize>)> = self
            .ordered_by_source
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        for (src, seq) in sources {
            for (idx, &ci) in seq.iter().enumerate() {
                let prev_end = (idx > 0).then(|| self.clips[seq[idx - 1]].end_time);
                let next_start = seq.get(idx + 1).map(|&n| self.clips[n].start_time);
                let bleed = match seq.get(idx + 1) {
                    Some(&n) => {
                        let gap = self.clips[n].start_time - self.clips[ci].end_time;
                        gap < 0.12
                            && ytp_text::word_to_phonemes_arc(&self.clips[n].word)
                                .is_some_and(|nph| {
                                    nph.first().is_some_and(|p| ytp_text::is_vowel(p))
                                })
                    }
                    None => false,
                };
                let c = &mut self.clips[ci];
                c.prev_end = prev_end;
                c.next_start = next_start;
                c.bleed_risk = bleed;
                let word = c.word.clone();
                let (end, dur) = (c.end_time, c.duration());
                let source_file = c.source_file.clone();
                self.word_positions
                    .entry(word.clone())
                    .or_default()
                    .push((src, idx));
                if dur >= MIN_DUR {
                    self.by_word.entry(word).or_default().push(ci);
                }
                if let Some(ns) = next_start {
                    if ns - end >= IDLE_MIN_GAP {
                        self.idle.push(IdleRegion {
                            source_file,
                            start: end + 0.06,
                            end: ns - 0.06,
                        });
                    }
                }
            }
        }
    }

    /// A pool from clips already carrying their neighbours (tests, tools).
    pub fn from_words(slug: &str, settings: &[(&str, &str)], words: Vec<(String, Vec<Clip>)>) -> Self {
        let mut pool = Pool {
            slug: slug.into(),
            settings: settings
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        };
        for (w, clips) in words {
            let mut idxs = Vec::new();
            for c in clips {
                pool.clips.push(c);
                idxs.push(pool.clips.len() - 1);
            }
            pool.by_word.insert(w, idxs);
        }
        pool
    }

    pub fn clip(&self, i: usize) -> &Clip {
        &self.clips[i]
    }

    pub fn word_clips(&self, word: &str) -> Vec<&Clip> {
        self.by_word
            .get(word)
            .map(|v| v.iter().map(|&i| &self.clips[i]).collect())
            .unwrap_or_default()
    }

    pub fn clip_count(&self, word: &str) -> usize {
        self.by_word.get(word).map_or(0, Vec::len)
    }

    /// Every word in `by_word` with its clip count, sorted most frequent first.
    pub fn word_counts(&self) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = self
            .by_word
            .iter()
            .map(|(w, clips)| (w.clone(), clips.len()))
            .collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// Every non-verbal noise label in `noise_by_word` with its clip count,
    /// sorted most frequent first.
    pub fn noise_counts(&self) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = self
            .noise_by_word
            .iter()
            .map(|(w, clips)| (w.clone(), clips.len()))
            .collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// Corpus words containing `phones` as a contiguous subsequence, ranked best first
    /// (`app/phonemes.py:group_sources` and `app/editor.py:splice_sources`).
    pub fn find_splice_sources(&self, phones: &[&str], limit: usize) -> Vec<SpliceSource> {
        let group = normalize_phone_query(phones);
        if group.is_empty() || limit == 0 {
            return Vec::new();
        }
        let idx = self.phone_index();

        let mut raw_matches: Vec<(usize, &PhoneOccurrence)> = Vec::new();
        let mut seen_words: HashSet<&str> = HashSet::new();

        if group.len() >= 2 {
            // Intersect via the rarest adjacent phoneme pair to avoid scanning every word.
            let mut best_k = 0usize;
            let mut best_bucket: Option<&[PhoneOccurrence]> = None;
            for k in 0..group.len() - 1 {
                let bucket = idx
                    .by_phone_seq
                    .get(&(group[k].clone(), group[k + 1].clone()))
                    .map_or(&[][..], Vec::as_slice);
                if best_bucket.is_none_or(|b| bucket.len() < b.len()) {
                    best_bucket = Some(bucket);
                    best_k = k;
                    if bucket.is_empty() {
                        break;
                    }
                }
            }
            for occ in best_bucket.unwrap_or(&[]) {
                let Some(start) = occ.pos.checked_sub(best_k) else {
                    continue;
                };
                if start + group.len() > occ.phones.len() {
                    continue;
                }
                if occ.phones[start..start + group.len()] != group {
                    continue;
                }
                if seen_words.insert(occ.word.as_str()) {
                    raw_matches.push((start, occ));
                }
            }
        } else {
            for occ in idx.by_phone.get(&group[0]).into_iter().flatten() {
                if seen_words.insert(occ.word.as_str()) {
                    raw_matches.push((occ.pos, occ));
                }
            }
        }

        let mut out: Vec<SpliceSource> = raw_matches
            .into_iter()
            .map(|(start, occ)| {
                let front_cut = start > 0;
                let end_cut = start + group.len() < occ.phones.len();
                let cuts = usize::from(front_cut) + usize::from(end_cut);
                let after_vowel = end_cut && ytp_text::is_vowel(&occ.phones[start + group.len() - 1]);
                let function_word = is_function_word(&occ.word);
                let mut sorted_clips = (*occ.clips).clone();
                sorted_clips.sort_by(|&a, &b| {
                    self.clips[b]
                        .duration()
                        .total_cmp(&self.clips[a].duration())
                });
                let max_dur = sorted_clips
                    .first()
                    .map_or(0.0, |&ci| self.clips[ci].duration());
                SpliceSource {
                    word: occ.word.clone(),
                    pos: start,
                    phones: Arc::clone(&occ.phones),
                    clips: occ.clips.len(),
                    cuts,
                    after_vowel,
                    function_word,
                    longest: (max_dur * 1000.0).round() / 1000.0,
                    clip_indices: sorted_clips,
                }
            })
            .collect();

        out.sort_by(|a, b| {
            (a.cuts, a.after_vowel, a.function_word, Reverse(a.clips.min(20)))
                .cmp(&(
                    b.cuts,
                    b.after_vowel,
                    b.function_word,
                    Reverse(b.clips.min(20)),
                ))
                .then_with(|| b.longest.total_cmp(&a.longest))
                .then_with(|| a.word.cmp(&b.word))
        });
        out.truncate(limit);
        out
    }

    /// Typing suggestions for autocomplete (`app/generate.py:suggest_next`):
    /// contiguous spoken run continuations after the longest matching suffix
    /// of `context`, plus prefix-matched corpus vocabulary sorted by clip count.
    pub fn suggest(&self, context: &str, prefix: &str, limit: usize) -> SuggestResult {
        if limit == 0 {
            return SuggestResult::default();
        }
        let _scope = self.scope();
        let all_ctx = ytp_text::tokenize::tokenize(context, self);
        let ctx = &all_ctx[all_ctx.len().saturating_sub(4)..];
        let prefix = ytp_text::tokenize::clean_word(prefix, false);

        let mut continuations: HashMap<String, usize> = HashMap::new();
        let mut matched_len = 0usize;

        for length in (1..=ctx.len()).rev() {
            let tail = &ctx[ctx.len() - length..];
            let mut found: HashMap<String, usize> = HashMap::new();
            for &(src, idx) in self.word_positions.get(&tail[0]).into_iter().flatten() {
                let Some(seq) = self.ordered_by_source.get(&src) else {
                    continue;
                };
                if idx + length >= seq.len() {
                    continue;
                }
                let mut ok = true;
                for k in 1..length {
                    if self.clips[seq[idx + k]].word != tail[k]
                        || self.clips[seq[idx + k]].start_time
                            - self.clips[seq[idx + k - 1]].end_time
                            > MAX_RUN_GAP
                    {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    continue;
                }
                let j = idx + length;
                if self.clips[seq[j]].start_time - self.clips[seq[j - 1]].end_time <= MAX_RUN_GAP {
                    let w = &self.clips[seq[j]].word;
                    if prefix.is_empty() || w.starts_with(&prefix) {
                        *found.entry(w.clone()).or_default() += 1;
                    }
                }
            }
            if !found.is_empty() {
                continuations = found;
                matched_len = length;
                break;
            }
        }

        let mut cont_list: Vec<SuggestContinuation> = continuations
            .into_iter()
            .map(|(word, sources)| SuggestContinuation { word, sources })
            .collect();
        cont_list.sort_by(|a, b| b.sources.cmp(&a.sources).then_with(|| a.word.cmp(&b.word)));
        cont_list.truncate(limit);

        let mut words = Vec::new();
        if !prefix.is_empty() {
            let seen: HashSet<&str> = cont_list.iter().map(|c| c.word.as_str()).collect();
            let mut cands: Vec<SuggestWord> = self
                .by_word
                .iter()
                .filter(|(w, _)| w.starts_with(&prefix) && !seen.contains(w.as_str()))
                .map(|(w, clips)| SuggestWord {
                    word: w.clone(),
                    clips: clips.len(),
                })
                .collect();
            cands.sort_by(|a, b| b.clips.cmp(&a.clips).then_with(|| a.word.cmp(&b.word)));
            cands.truncate(limit);
            words = cands;
        }

        SuggestResult {
            continuations: cont_list,
            matched_len,
            words,
        }
    }

    /// Net votes for `id` as a take of `word`.
    pub fn vote(&self, word: &str, id: i64) -> i64 {
        let get = |w: &str| {
            self.splice_scores
                .get(w)
                .and_then(|m| m.get(&id))
                .copied()
                .unwrap_or(0)
        };
        if word.chars().any(char::is_uppercase) {
            get(&word.to_lowercase())
        } else {
            get(word)
        }
    }

    /// `clip id -> cost adjustment` for splicing `word` (downvotes dear,
    /// upvotes cheap); unvoted clips are omitted.
    pub fn penalties(&self, word: &str) -> HashMap<i64, i64> {
        self.splice_scores
            .get(&word.to_lowercase())
            .map(|m| {
                m.iter()
                    .filter(|(_, s)| **s != 0)
                    .map(|(c, s)| (*c, -*s))
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl ytp_text::Lexicon for Pool {
    fn clip_count(&self, word: &str) -> usize {
        Pool::clip_count(self, word)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn row(id: i64, source_id: i64, word: &str, start: f64, end: f64) -> ClipRow {
        ClipRow {
            id,
            source_id,
            word: word.into(),
            start_time: start,
            end_time: end,
            source_file: "downloads/a.mp4".into(),
            edited: false,
            phones: None,
        }
    }

    #[test]
    fn phone_index_splice_sources_suggest_and_counts() {
        let mut data = CorpusData {
            name: "t".into(),
            dir: PathBuf::from("/tmp/ytp-pool-test"),
            clips: vec![
                row(1, 1, "cat", 0.0, 0.3),
                row(2, 1, "sat", 0.35, 0.7),
                row(3, 1, "down", 0.75, 1.1),
                row(4, 2, "cat", 0.0, 0.4),
                row(5, 2, "sat", 0.42, 0.8),
                row(6, 2, "quickly", 0.85, 1.3),
                row(7, 2, "bat", 2.0, 2.3),
                row(8, 2, "at", 3.0, 3.2),
            ],
            noises: vec![
                row(100, 1, "click", 4.0, 4.1),
                row(101, 1, "click", 5.0, 5.1),
                row(102, 2, "spew", 4.0, 4.3),
            ],
            ..Default::default()
        };
        let pool = Pool::build(&data);

        // word_counts and noise_counts
        let wc = pool.word_counts();
        assert_eq!(wc[0], ("cat".into(), 2));
        assert_eq!(wc[1], ("sat".into(), 2));
        let nc = pool.noise_counts();
        assert_eq!(nc, vec![("click".into(), 2), ("spew".into(), 1)]);

        // find_splice_sources ranks whole non-function word "at" first (0 cuts, not func? wait: "at" is func word -> still 0 cuts beats 1-cut)
        let srcs = pool.find_splice_sources(&["AE1", "T"], 10);
        assert!(!srcs.is_empty());
        assert_eq!(srcs[0].word, "at");
        assert_eq!(srcs[0].cuts, 0);
        assert!(srcs.iter().any(|s| s.word == "cat" && s.pos == 1 && s.cuts == 1));
        assert!(srcs.iter().any(|s| s.word == "bat" && s.pos == 1 && s.cuts == 1));

        // Suggest continuations and vocabulary prefix completions
        let sug = pool.suggest("cat sat", "", 10);
        assert_eq!(sug.matched_len, 2);
        assert_eq!(sug.continuations.len(), 2);

        let sug_pref = pool.suggest("cat", "s", 10);
        assert_eq!(sug_pref.continuations, vec![SuggestContinuation { word: "sat".into(), sources: 2 }]);
        let sug_b = pool.suggest("hello", "ba", 10);
        assert_eq!(sug_b.matched_len, 0);
        assert_eq!(sug_b.words, vec![SuggestWord { word: "bat".into(), clips: 1 }]);

        // Cache invalidation when pron changes
        data.pronunciations = Some("cat,K AA T\n".into());
        let mut p2 = Pool::from_words(
            "t",
            &[],
            vec![("cat".into(), pool.word_clips("cat").into_iter().cloned().collect())],
        );
        assert_eq!(p2.find_splice_sources(&["AE", "T"], 5).len(), 1);
        p2.pron = Pool::build(&data).pron;
        assert!(p2.find_splice_sources(&["AE", "T"], 5).is_empty());
        assert_eq!(p2.find_splice_sources(&["AA", "T"], 5).len(), 1);
    }
}
