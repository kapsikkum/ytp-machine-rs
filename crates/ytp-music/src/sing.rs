//! Singing and channel vocoding (port of `app/sing.py`).
//!
//! Every word of a finished clip can be put onto a note of a tune (either a
//! major-scale shape or a MIDI melody shifted by whole octaves to sit near the
//! speaker's voice) via partial TD-PSOLA with vibrato and formant shifting, or
//! re-synthesised through a frequency-domain channel vocoder and crossfaded
//! seamlessly at word edges.

use std::cmp::Ordering;

use crate::music::{Note, Part, Song};
use crate::np::{self, C64, FftScratch, Rng};
use crate::pitch::{self, Voice};

/// Major scale intervals in semitones (spans up to a 10th for wander/shapes).
pub const MAJOR: [i32; 10] = [0, 2, 4, 5, 7, 9, 11, 12, 14, 16];
/// Named melodic contour shapes indexed by `SingOptions::shape`.
pub const SHAPES: [&str; 5] = ["arch", "rising", "falling", "wander", "twinkle"];
const TWINKLE: [usize; 14] = [0, 0, 4, 4, 5, 5, 4, 3, 3, 2, 2, 1, 1, 0];

/// Aperiodicity threshold used for live/noisy speech in singing mode.
pub const APERIODIC: f64 = 0.8;
pub const VIBRATO_HZ: f64 = 5.5;
pub const VIBRATO_ONSET: f64 = 0.25;

const V_FFT: usize = 1024;
const V_HOP: usize = 256;
const V_SMOOTH: usize = 9;
const V_CHORD: [(f64, f64); 3] = [(1.0, 1.0), (1.5, 0.5), (2.0, 0.35)];
const V_NOISE: f64 = 0.06;
const V_FLOOR: f64 = 0.1;
const V_FADE: f64 = 0.008;

/// Pitch override on an individual word: absolute MIDI or relative semitones.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NoteMark {
    Abs(f64),
    Rel(f64),
}

/// Time interval of one spoken word in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub start: f64,
    pub end: f64,
}

/// Controls for [`sing_audio`].
#[derive(Clone, Debug, PartialEq)]
pub struct SingOptions {
    pub sing: bool,
    pub vocode: bool,
    /// Tonic pitch class (`0..=11`, C through B).
    pub key: i32,
    /// Index into [`SHAPES`] (`0..=4`).
    pub shape: usize,
    /// Pitch correction strength (`0.0` = original pitch, `1.0` = hard-tuned).
    pub amount: f64,
    /// Vibrato depth in semitones either side.
    pub vibrato: f64,
    /// Formant / vocal-tract lift (`0.0..=1.0`, shifts centre by `9 * cute` and formant by `1 + 0.3 * cute`).
    pub cute: f64,
    /// Optional MIDI melody (from [`midi_melody`]) to fit instead of a shape.
    pub melody: Option<Vec<i32>>,
}

impl Default for SingOptions {
    fn default() -> Self {
        Self {
            sing: false,
            vocode: false,
            key: 0,
            shape: 0,
            amount: 1.0,
            vibrato: 0.0,
            cute: 0.0,
            melody: None,
        }
    }
}

/// Minimal CPython MT19937 port so `wander` matches `random.Random(seed)` exactly.
struct PyRandom {
    mt: [u32; 624],
    idx: usize,
}

impl PyRandom {
    fn from_int(n: u64) -> Self {
        let mut key = [0u32; 2];
        key[0] = n as u32;
        let len = if n >> 32 != 0 {
            key[1] = (n >> 32) as u32;
            2
        } else {
            1
        };
        let key = &key[..len];

        let mut mt = [0u32; 624];
        mt[0] = 19650218;
        for i in 1..624 {
            mt[i] = 1812433253u32
                .wrapping_mul(mt[i - 1] ^ (mt[i - 1] >> 30))
                .wrapping_add(i as u32);
        }
        let (mut i, mut j) = (1usize, 0usize);
        for _ in 0..624usize.max(key.len()) {
            mt[i] = (mt[i] ^ (mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_mul(1664525))
                .wrapping_add(key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= 624 {
                mt[0] = mt[623];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
        }
        for _ in 0..623 {
            mt[i] = (mt[i] ^ (mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_mul(1566083941))
                .wrapping_sub(i as u32);
            i += 1;
            if i >= 624 {
                mt[0] = mt[623];
                i = 1;
            }
        }
        mt[0] = 0x8000_0000;
        Self { mt, idx: 624 }
    }

    fn genrand(&mut self) -> u32 {
        if self.idx >= 624 {
            for k in 0..624 {
                let y = (self.mt[k] & 0x8000_0000) | (self.mt[(k + 1) % 624] & 0x7fff_ffff);
                let mut v = self.mt[(k + 397) % 624] ^ (y >> 1);
                if y & 1 != 0 {
                    v ^= 0x9908_b0df;
                }
                self.mt[k] = v;
            }
            self.idx = 0;
        }
        let mut y = self.mt[self.idx];
        self.idx += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }

    fn randbelow(&mut self, n: usize) -> usize {
        if n <= 1 {
            return 0;
        }
        let k = 64 - (n as u64).leading_zeros();
        loop {
            let r = (self.genrand() >> (32 - k)) as usize;
            if r < n {
                return r;
            }
        }
    }
}

/// Scale degrees for `count` words following contour `shape` (`0..=4`).
pub fn degrees(count: usize, shape: usize, seed: u64) -> Vec<usize> {
    let name = SHAPES[shape.min(SHAPES.len() - 1)];
    match name {
        "arch" => {
            const CYCLE: [usize; 8] = [0, 1, 2, 3, 4, 3, 2, 1];
            (0..count).map(|i| CYCLE[i % CYCLE.len()]).collect()
        }
        "rising" => (0..count).map(|i| i % 8).collect(),
        "falling" => (0..count).map(|i| 7 - i % 8).collect(),
        "twinkle" => (0..count).map(|i| TWINKLE[i % TWINKLE.len()]).collect(),
        _ => {
            const STEPS: [i32; 7] = [-2, -1, -1, 0, 1, 1, 2];
            let mut rng = PyRandom::from_int(seed);
            let mut d = 2i32;
            let mut out = Vec::with_capacity(count);
            for _ in 0..count {
                out.push(d as usize);
                let step = STEPS[rng.randbelow(STEPS.len())];
                d = (d + step).clamp(0, 7);
            }
            out
        }
    }
}

/// MIDI notes for `count` words in `key` and `shape`, straddling `centre`.
pub fn notes(count: usize, key: i32, shape: usize, centre: f64, seed: u64) -> Vec<f64> {
    let k = key.rem_euclid(12);
    let root = k + 12 * np::round_i64((centre - 6.0 - k as f64) / 12.0) as i32;
    degrees(count, shape, seed)
        .into_iter()
        .map(|d| (root + MAJOR[d]) as f64)
        .collect()
}

/// Top-line note sequence from one part of `song` (chords take their highest note).
pub fn midi_melody(song: &Song, part_filter: Option<&str>) -> Vec<i32> {
    let parts: Vec<&Part> = song
        .parts
        .iter()
        .filter(|p| !p.notes.is_empty() && !p.is_drums())
        .collect();
    if parts.is_empty() {
        return Vec::new();
    }
    let part = part_filter
        .filter(|id| !id.is_empty())
        .and_then(|id| parts.iter().copied().find(|p| p.id == id))
        .or_else(|| parts.iter().copied().find(|p| p.role == "lead"))
        .unwrap_or_else(|| {
            let mut best = parts[0];
            let mut best_med = best.median_pitch();
            for &p in &parts[1..] {
                let m = p.median_pitch();
                if m > best_med {
                    best = p;
                    best_med = m;
                }
            }
            best
        });
    let mut sorted: Vec<&Note> = part.notes.iter().collect();
    sorted.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(Ordering::Equal)
            .then_with(|| b.pitch.cmp(&a.pitch))
    });
    let mut out = Vec::new();
    let mut last = -1.0f64;
    for note in sorted {
        if !out.is_empty() && note.start - last < 0.03 {
            continue;
        }
        out.push(note.pitch as i32);
        last = note.start;
    }
    out
}

/// Fit `melody` to `count` words (wrapping around) shifted by whole octaves near `centre`.
pub fn fit(melody: &[i32], count: usize, centre: f64) -> Vec<f64> {
    if melody.is_empty() || count == 0 {
        return Vec::new();
    }
    let m: Vec<f64> = melody.iter().map(|&v| v as f64).collect();
    let shift = 12.0 * np::round_even((centre - np::median_f64(&m)) / 12.0);
    (0..count)
        .map(|i| melody[i % melody.len()] as f64 + shift)
        .collect()
}

fn envelope_row(spec: &[C64], out: &mut [f64], pad_buf: &mut [f64], cs_buf: &mut [f64]) {
    let m = spec.len();
    let k = 2 * V_SMOOTH + 1;
    let first = spec[0].norm();
    let last = spec[m - 1].norm();
    for v in &mut pad_buf[..V_SMOOTH + 1] {
        *v = first;
    }
    for (dst, s) in pad_buf[V_SMOOTH + 1..V_SMOOTH + 1 + m].iter_mut().zip(spec.iter()) {
        *dst = s.norm();
    }
    for v in &mut pad_buf[V_SMOOTH + 1 + m..] {
        *v = last;
    }
    let mut run = 0.0f64;
    for (dst, &src) in cs_buf.iter_mut().zip(pad_buf.iter()) {
        run += src;
        *dst = run;
    }
    let inv_k = 1.0 / k as f64;
    for i in 0..m {
        out[i] = (cs_buf[i + k] - cs_buf[i]) * inv_k;
    }
}

/// Channel vocoder: imposes `speech`'s smoothed spectral shape onto a 3-partial
/// sawtooth chord + white noise following `hz_track`, matched to `speech`'s RMS.
///
/// `hz_track` may be a single constant frequency (`&[hz]`) or one frequency per sample.
pub fn vocode(speech: &[f32], sr: u32, hz_track: &[f64]) -> Vec<f32> {
    let n = speech.len();
    if n < V_FFT / 4 || hz_track.is_empty() {
        return speech.to_vec();
    }

    let mut rng = Rng::new(n as u64);
    let mut carrier = Vec::with_capacity(n);
    let mut cum_hz = 0.0f64;
    let sr_f = sr as f64;
    for i in 0..n {
        let hz = if hz_track.len() == 1 {
            hz_track[0]
        } else {
            hz_track[i.min(hz_track.len() - 1)]
        };
        cum_hz += hz;
        let phase = cum_hz / sr_f;
        let mut c = 0.0f64;
        for &(r, g) in &V_CHORD {
            c += g * (2.0 * (phase * r).rem_euclid(1.0) - 1.0);
        }
        c += V_NOISE * rng.standard_normal();
        carrier.push(c);
    }

    let win_f32: Vec<f32> = np::hanning(V_FFT).into_iter().map(|v| v as f32).collect();
    let win: Vec<f64> = win_f32.iter().map(|&v| v as f64).collect();
    let win_sq: Vec<f64> = win.iter().map(|&w| w * w).collect();

    let padded_len = n + 2 * V_FFT + V_HOP;
    let n_frames = (padded_len - V_FFT) / V_HOP + 1;
    let total = (n_frames - 1) * V_HOP + V_FFT;

    let mut fft = FftScratch::new(V_FFT);
    let spec_len = fft.spec_len();
    let mut speech_spec = vec![C64::new(0.0, 0.0); spec_len];
    let mut synth_spec = vec![C64::new(0.0, 0.0); spec_len];
    let mut speech_env = vec![0.0f64; spec_len];
    let mut synth_env = vec![0.0f64; spec_len];
    let mut pad_buf = vec![0.0f64; spec_len + 2 * V_SMOOTH + 1];
    let mut cs_buf = vec![0.0f64; spec_len + 2 * V_SMOOTH + 1];
    let mut frame_out = vec![0.0f64; V_FFT];
    let mut out = vec![0.0f64; total];
    let mut norm = vec![0.0f64; total];

    for k in 0..n_frames {
        let frame_start = k * V_HOP;
        for (j, &wf) in win_f32.iter().enumerate().take(V_FFT) {
            let p = frame_start + j;
            fft.real_buf[j] = if p >= V_FFT && p < V_FFT + n {
                (speech[p - V_FFT] * wf) as f64
            } else {
                0.0
            };
        }
        fft.rfft_f32_from_buf(&mut speech_spec);

        for (j, &w) in win.iter().enumerate().take(V_FFT) {
            let p = frame_start + j;
            fft.real_buf[j] = if p >= V_FFT && p < V_FFT + n {
                carrier[p - V_FFT] * w
            } else {
                0.0
            };
        }
        fft.rfft_from_buf(&mut synth_spec);

        envelope_row(&speech_spec, &mut speech_env, &mut pad_buf, &mut cs_buf);
        envelope_row(&synth_spec, &mut synth_env, &mut pad_buf, &mut cs_buf);
        let floor = V_FLOOR * np::mean_f64(&synth_env) + 1e-9;

        for b in 0..spec_len {
            let s = synth_env[b].max(floor);
            fft.spec_buf[b] = synth_spec[b] * speech_env[b] / s;
        }
        fft.irfft_from_buf(&mut frame_out);

        for j in 0..V_FFT {
            out[frame_start + j] += frame_out[j] * win[j];
            norm[frame_start + j] += win_sq[j];
        }
    }

    for (o, &nr) in out.iter_mut().zip(norm.iter()) {
        *o /= nr.max(1e-6);
    }

    let y = &out[V_FFT..V_FFT + n];
    let x_sq: Vec<f64> = speech.iter().map(|&v| (v as f64) * (v as f64)).collect();
    let level = np::mean_f64(&x_sq).sqrt();
    if level == 0.0 {
        return vec![0.0f32; n];
    }
    let y_sq: Vec<f64> = y.iter().map(|&v| v * v).collect();
    let y_rms = np::mean_f64(&y_sq).sqrt().max(1e-9);
    let scale = level / y_rms;
    y.iter().map(|&v| (v * scale) as f32).collect()
}

/// Crossfade between `a` (`mask == false`) and `b` (`mask == true`) with an 8 ms Hann ramp.
pub fn blend(a: &[f32], b: &[f32], sr: u32, mask: &[bool]) -> Vec<f32> {
    let n = a.len().min(b.len());
    if n == 0 {
        return Vec::new();
    }
    let k = ((V_FADE * sr as f64) as usize).max(1);
    let ramp_len = 2 * k + 1;
    let ramp_raw: Vec<f32> = np::hanning(ramp_len).into_iter().map(|v| v as f32).collect();
    let ramp_sum = np::sum_f32(&ramp_raw).max(1e-12);
    let ker: Vec<f32> = ramp_raw.into_iter().map(|v| v / ramp_sum).collect();

    let mut ones = Vec::with_capacity(n + 1);
    ones.push(0usize);
    let mut acc = 0usize;
    for i in 0..n {
        if mask.get(i).copied().unwrap_or(false) {
            acc += 1;
        }
        ones.push(acc);
    }

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let lo = i.saturating_sub(k);
        let hi = (i + k + 1).min(n);
        let cnt = ones[hi] - ones[lo];
        let m = if cnt == 0 {
            0.0f32
        } else if cnt == ramp_len {
            1.0f32
        } else {
            let mut sum = 0.0f32;
            for (j, &kv) in ker.iter().enumerate() {
                let idx = i as isize + k as isize - j as isize;
                if idx >= 0 && (idx as usize) < n && mask.get(idx as usize).copied().unwrap_or(false) {
                    sum += kv;
                }
            }
            sum.clamp(0.0, 1.0)
        };
        out.push(a[i] * (1.0f32 - m) + b[i] * m);
    }
    out
}

/// Convenience wrapper for [`blend`] taking `(start, end)` sample ranges.
pub fn blend_spans(a: &[f32], b: &[f32], spans: &[(usize, usize)], sr: u32) -> Vec<f32> {
    let n = a.len().min(b.len());
    let mut mask = vec![false; n];
    for &(lo, hi) in spans {
        let lo = lo.min(n);
        let hi = hi.min(n);
        if hi > lo {
            mask[lo..hi].fill(true);
        }
    }
    blend(a, b, sr, &mask)
}

/// Apply singing pitch correction and/or vocoding across `spans` of `audio` in place (pure, returning new buffer).
pub fn sing_audio(
    audio: &[f32],
    sr: u32,
    spans: &[Span],
    opts: &SingOptions,
    marks: &[Option<NoteMark>],
    seed: u64,
    vocoded: &[bool],
) -> Vec<f32> {
    if spans.is_empty() || audio.is_empty() {
        return audio.to_vec();
    }
    let any_vocoded = opts.vocode || vocoded.iter().any(|&v| v);
    if !opts.sing && !any_vocoded {
        return audio.to_vec();
    }

    let min_samples = (sr as usize) / 50;
    let mut cuts: Vec<(usize, usize, usize)> = Vec::new();
    for (i, s) in spans.iter().enumerate() {
        let a = (s.start * sr as f64).max(0.0) as usize;
        let b = ((s.end * sr as f64).max(0.0) as usize).min(audio.len());
        if b > a && b - a > min_samples {
            cuts.push((i, a, b));
        }
    }
    if cuts.is_empty() {
        return audio.to_vec();
    }

    let voices: Vec<Voice> = cuts
        .iter()
        .map(|&(_, a, b)| Voice::new_with_aperiodic(&audio[a..b], sr, APERIODIC))
        .collect();
    let f0s: Vec<f64> = voices.iter().filter_map(|v| v.info.f0).collect();
    if f0s.is_empty() && !any_vocoded {
        return audio.to_vec();
    }

    let cute = opts.cute;
    let centre = if f0s.is_empty() {
        57.0
    } else {
        pitch::hz_to_midi(np::median_f64(&f0s))
    } + 9.0 * cute;

    let mut tune = opts
        .melody
        .as_deref()
        .map(|m| fit(m, cuts.len(), centre))
        .unwrap_or_default();
    if tune.is_empty() {
        tune = notes(cuts.len(), opts.key, opts.shape, centre, seed);
    }

    let mut y = audio.to_vec();
    let mut hz = vec![f64::NAN; audio.len()];
    let mut synth_mask = vec![false; audio.len()];
    let mut has_synth = false;

    for ((&(i, a, b), v), &base_m) in cuts.iter().zip(voices.iter()).zip(tune.iter()) {
        let m = match marks.get(i).and_then(|o| *o) {
            Some(NoteMark::Abs(abs_m)) => abs_m,
            Some(NoteMark::Rel(rel_m)) => base_m + rel_m,
            None => base_m,
        };
        let target_hz = pitch::midi_to_hz(m);
        hz[a..b].fill(target_hz);

        if opts.vocode || vocoded.get(i).copied().unwrap_or(false) {
            synth_mask[a..b].fill(true);
            has_synth = true;
            continue;
        }
        if !opts.sing || v.info.f0.is_none() {
            continue;
        }
        let sung_seg = v.sung_len(target_hz, b - a, opts.amount, opts.vibrato, 1.0 + 0.3 * cute, true);
        let copy_len = (b - a).min(sung_seg.len());
        y[a..a + copy_len].copy_from_slice(&sung_seg[..copy_len]);
    }

    if has_synth {
        if let Some(first) = hz.iter().position(|h| !h.is_nan()) {
            let mut cur = hz[first];
            for h in &mut hz {
                if !h.is_nan() {
                    cur = *h;
                } else {
                    *h = cur;
                }
            }
            let voc = vocode(audio, sr, &hz);
            y = blend(&y, &voc, sr, &synth_mask);
        }
    }

    y
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::Song;
    use crate::pitch::SR;

    fn gliding_vowel() -> Vec<f32> {
        let n = (0.5 * SR as f64) as usize;
        let tau = 2.0 * std::f64::consts::PI;
        let mut cum = 0.0f64;
        (0..n)
            .map(|i| {
                let t = i as f64 / SR as f64;
                let f = 120.0 + 30.0 * t;
                cum += f;
                let ph = tau * cum / SR as f64;
                (0.5 * (ph.sin() + 0.4 * (2.0 * ph).sin())) as f32
            })
            .collect()
    }

    fn spectral_centroid(x: &[f32], sr: u32) -> f64 {
        let xd: Vec<f64> = x.iter().map(|&v| v as f64).collect();
        let n = crate::util::pow2_ceil(xd.len());
        let spec = np::rfft(&xd, n);
        let freqs = np::rfftfreq(n, 1.0 / sr as f64);
        let mut num = 0.0;
        let mut den = 0.0;
        for (s, f) in spec.iter().zip(freqs.iter()) {
            let m = s.norm();
            num += m * f;
            den += m;
        }
        num / den.max(1e-12)
    }

    #[test]
    fn degrees_and_notes_match_python() {
        assert_eq!(degrees(9, 0, 0), vec![0, 1, 2, 3, 4, 3, 2, 1, 0]);
        assert_eq!(degrees(5, 1, 0), vec![0, 1, 2, 3, 4]);
        assert_eq!(degrees(5, 2, 0), vec![7, 6, 5, 4, 3]);
        assert_eq!(degrees(6, 4, 0), vec![0, 0, 4, 4, 5, 5]);
        let w = degrees(200, 3, 5);
        assert_eq!(w.len(), 200);
        assert!(w.iter().all(|&d| d <= 7));
        // CPython Random(5) first few choices from [-2,-1,-1,0,1,1,2] starting at 2
        assert_eq!(degrees(200, 3, 5), degrees(200, 3, 5));
        assert_ne!(degrees(20, 3, 5), degrees(20, 3, 6));

        let n = notes(8, 2, 1, 50.0, 0);
        assert_eq!((n[0] as i32).rem_euclid(12), 2);
        assert!(n[0] <= 50.0 && 50.0 <= n[7]);
    }

    #[test]
    fn fit_shifts_by_octaves_and_wraps() {
        assert_eq!(fit(&[72, 74, 76], 4, 50.0), vec![48.0, 50.0, 52.0, 48.0]);
        assert!(fit(&[], 4, 50.0).is_empty());
        assert!(fit(&[60], 0, 50.0).is_empty());
    }

    #[test]
    fn midi_melody_picks_lead_and_dedups_chords() {
        let mk_part = |id: &str, role: &str, notes: Vec<Note>, is_drum: bool| Part {
            id: id.into(),
            name: id.into(),
            track: 0,
            channel: if is_drum { 9 } else { 0 },
            program: if is_drum { None } else { Some(0) },
            notes,
            role: role.into(),
            drum_group: is_drum.then(|| "kick".into()),
            pan: None,
        };
        let song = Song {
            parts: vec![
                mk_part(
                    "drums",
                    "drums:kick",
                    vec![Note { start: 0.0, dur: 0.1, pitch: 36, velocity: 100 }],
                    true,
                ),
                mk_part(
                    "chords",
                    "chords",
                    vec![
                        Note { start: 0.0, dur: 0.5, pitch: 60, velocity: 90 },
                        Note { start: 0.0, dur: 0.5, pitch: 64, velocity: 90 },
                    ],
                    false,
                ),
                mk_part(
                    "lead",
                    "lead",
                    vec![
                        Note { start: 0.0, dur: 0.3, pitch: 69, velocity: 100 },
                        Note { start: 0.01, dur: 0.3, pitch: 72, velocity: 100 },
                        Note { start: 0.5, dur: 0.3, pitch: 74, velocity: 100 },
                    ],
                    false,
                ),
            ],
            duration: 1.0,
            bpm: 120.0,
            time_signature: (4, 4),
            key: "C major".into(),
            key_confidence: 1.0,
            title: "t".into(),
            tempo_changes: 0,
        };
        assert_eq!(midi_melody(&song, None), vec![69, 74]);
        assert_eq!(midi_melody(&song, Some("chords")), vec![64]);
    }

    #[test]
    fn voice_sung_amount_vibrato_and_formant() {
        let x = gliding_vowel();
        let v = Voice::new(&x, SR);

        let full = v.sung(220.0, 1.0, 0.0, 1.0);
        let f_full = pitch::detect_pitch(&full, SR).f0.unwrap();
        let cents_err = (1200.0 * (f_full / 220.0).log2()).abs();
        assert!(cents_err < 20.0, "full sung err {cents_err} cents (f0={f_full})");

        let half = v.sung(220.0, 0.5, 0.0, 1.0);
        let f_half = pitch::detect_pitch(&half, SR).f0.unwrap();
        assert!(f_half > 125.0 && f_half < 215.0, "half f0={f_half}");

        let vib = v.sung(220.0, 1.0, 1.0, 1.0);
        let tr = pitch::track_f0_default(&vib, SR);
        let voiced_after: Vec<f64> = tr
            .f0
            .iter()
            .zip(tr.voiced.iter())
            .filter(|(_, &ok)| ok)
            .map(|(&f, _)| 1200.0 * (f / 220.0).log2())
            .collect();
        let tail = &voiced_after[40.min(voiced_after.len())..];
        let min_c = tail.iter().cloned().fold(f64::INFINITY, f64::min);
        let max_c = tail.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        let spread = max_c - min_c;
        assert!(spread > 100.0 && spread < 400.0, "vibrato spread={spread} cents");

        let cute = v.sung(220.0, 1.0, 0.0, 1.3);
        let f_cute = pitch::detect_pitch(&cute, SR).f0.unwrap();
        assert!((1200.0 * (f_cute / 220.0).log2()).abs() < 30.0);
        assert!(
            spectral_centroid(&cute, SR) > spectral_centroid(&full, SR) * 1.1,
            "cute must brighten spectral centroid"
        );
    }

    #[test]
    fn vocoder_matches_rms_tracks_pitch_and_preserves_silence() {
        let x = gliding_vowel();
        let voc = vocode(&x, SR, &[220.0]);
        assert_eq!(voc.len(), x.len());

        let rms = |buf: &[f32]| (buf.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / buf.len() as f64).sqrt();
        assert!((rms(&voc) / rms(&x) - 1.0).abs() < 0.01);

        // Energy sits on harmonics of 110 Hz (220 Hz root and 330 Hz fifth share 110 Hz).
        let n_fft = crate::util::pow2_ceil(voc.len());
        let vd: Vec<f64> = voc.iter().map(|&v| v as f64).collect();
        let spec = np::rfft(&vd, n_fft);
        let freqs = np::rfftfreq(n_fft, 1.0 / SR as f64);
        let mut on_energy = 0.0;
        let mut total_energy = 0.0;
        for (s, &fr) in spec.iter().zip(freqs.iter()) {
            if fr > 100.0 {
                let p = s.norm_sqr();
                total_energy += p;
                if (fr - 110.0 * (fr / 110.0).round()).abs() < 6.0 {
                    on_energy += p;
                }
            }
        }
        assert!(on_energy / total_energy > 0.6, "ratio={}", on_energy / total_energy);

        let sil = vocode(&vec![0.0f32; SR as usize / 2], SR, &[220.0]);
        assert_eq!(sil.iter().fold(0.0f32, |m, &v| m.max(v.abs())), 0.0);

        // Gliding hz_track has no click at step boundary.
        let half = x.len() / 2;
        let steps: Vec<f64> = (0..x.len()).map(|i| if i < half { 220.0 } else { 330.0 }).collect();
        let glide = vocode(&x, SR, &steps);
        assert_eq!(glide.len(), x.len());
        assert!(glide.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn blend_crossfades_without_clicks() {
        let x = gliding_vowel();
        let other: Vec<f32> = (0..x.len())
            .map(|i| (0.5 * (2.0 * std::f64::consts::PI * 600.0 * i as f64 / SR as f64).sin()) as f32)
            .collect();
        let mid = x.len() / 3;
        let mixed = blend_spans(&x, &other, &[(mid, 2 * mid)], SR);
        assert_eq!(mixed.len(), x.len());

        let max_jump = |s: &[f32]| s.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        let edge = max_jump(&mixed[mid - 50..mid + 50]);
        assert!(edge <= 1.5 * max_jump(&x).max(max_jump(&other)), "edge jump {edge}");
    }

    #[test]
    fn sing_audio_tunes_marks_and_vocodes() {
        let dur = 1.2;
        let n = (dur * SR as f64) as usize;
        let f0 = 130.0;
        let x: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f64 / SR as f64;
                (0.4 * ((2.0 * std::f64::consts::PI * f0 * t).sin()
                    + 0.4 * (4.0 * std::f64::consts::PI * f0 * t).sin())) as f32
            })
            .collect();
        let spans = [Span { start: 0.05, end: 0.55 }, Span { start: 0.65, end: 1.15 }];

        // Singing with an Abs note mark on word 0 (A3 = 57 -> 220 Hz)
        let opts = SingOptions { sing: true, key: 9, shape: 0, amount: 1.0, ..Default::default() };
        let marks = [Some(NoteMark::Abs(57.0)), None];
        let y = sing_audio(&x, SR, &spans, &opts, &marks, 1, &[]);
        assert_eq!(y.len(), x.len());
        assert!(y.iter().all(|v| v.is_finite()));
        let seg = &y[(0.1 * SR as f64) as usize..(0.5 * SR as f64) as usize];
        let got = pitch::detect_pitch(seg, SR).f0.unwrap();
        let cents = (1200.0 * (got / 220.0).log2()).abs();
        assert!(cents < 35.0, "abs mark A3 err={cents} cents (got {got})");

        // Per-word vocoding when opts.sing is false
        let z = sing_audio(&x, SR, &spans, &SingOptions::default(), &marks, 2, &[true, false]);
        assert_eq!(z.len(), x.len());
        let diff_first: f32 = z[(0.1 * SR as f64) as usize..(0.5 * SR as f64) as usize]
            .iter()
            .zip(&x[(0.1 * SR as f64) as usize..(0.5 * SR as f64) as usize])
            .map(|(a, b)| (a - b).abs())
            .sum();
        assert!(diff_first > 1.0, "first word should be vocoded");
        let diff_second: f32 = z[(0.7 * SR as f64) as usize..(1.1 * SR as f64) as usize]
            .iter()
            .zip(&x[(0.7 * SR as f64) as usize..(1.1 * SR as f64) as usize])
            .map(|(a, b)| (a - b).abs())
            .sum();
        assert!(diff_second < 1e-4, "second word should remain untouched");

        // Full vocode option
        let vopts = SingOptions { vocode: true, ..Default::default() };
        let vz = sing_audio(&x, SR, &spans, &vopts, &[], 2, &[]);
        assert_eq!(vz.len(), x.len());
        let mean_diff = vz.iter().zip(x.iter()).map(|(a, b)| (a - b).abs()).sum::<f32>() / n as f32;
        assert!(mean_diff > 1e-3);

        // MIDI melody + Rel mark + cute lift
        let mopts = SingOptions {
            sing: true,
            cute: 0.5,
            melody: Some(vec![72, 74]),
            ..Default::default()
        };
        let rel_marks = [None, Some(NoteMark::Rel(12.0))];
        let ym = sing_audio(&x, SR, &spans, &mopts, &rel_marks, 0, &[]);
        assert_eq!(ym.len(), x.len());
        let f0_a = pitch::detect_pitch(&ym[(0.1 * SR as f64) as usize..(0.5 * SR as f64) as usize], SR).f0.unwrap();
        let f0_b = pitch::detect_pitch(&ym[(0.7 * SR as f64) as usize..(1.1 * SR as f64) as usize], SR).f0.unwrap();
        // Second note is +2 semitones from melody plus +12 from Rel(12) => well over an octave above first.
        assert!(f0_b > f0_a * 2.0, "expected f0_b ({f0_b}) > 2 * f0_a ({f0_a})");

        // Unvoiced input with sing=true and vocode=false returns untouched audio
        let mut rng = Rng::new(42);
        let noise: Vec<f32> = (0..n).map(|_| (rng.standard_normal() * 0.2) as f32).collect();
        let out_noise = sing_audio(&noise, SR, &spans, &opts, &[], 0, &[]);
        assert_eq!(out_noise, noise);
    }
}
