//! Acoustic delivery features for corpus clips (`pitch`, `pitch_start`,
//! `pitch_end`, `movement`, `loudness`, `pace`, `brightness`) and deterministic
//! k-means++ tone categorisation, matching `ytp-machine/app/prosody.py` and
//! `scripts/measure_tone.py`.

use std::collections::HashMap;
use std::f64::consts::PI;
use std::path::Path;
use std::process::Command;

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde::{Deserialize, Serialize};
use ytp_core::{Error, Result};

pub const SR: u32 = 16_000;

pub const FEATURES: [&str; 7] = [
    "pitch",
    "pitch_start",
    "pitch_end",
    "movement",
    "loudness",
    "pace",
    "brightness",
];

const SHAPE_FEATURES: [usize; 5] = [0, 3, 4, 5, 6]; // pitch, movement, loudness, pace, brightness
const CATEGORIES: usize = 5;
const PER_CATEGORY: usize = 100;
const EDGE_FRAMES: usize = 4;
const BRIGHT_HZ: f64 = 2000.0;
const CAP: f64 = 3.0;

const FRAME_SEC: f64 = 0.040;
const HOP_SEC: f64 = 0.005;
const FMIN_HZ: f64 = 60.0;
const FMAX_HZ: f64 = 600.0;
const YIN_THRESH: f64 = 0.15;
const APERIODIC: f64 = 0.35;
const SILENCE: f64 = 0.05;

#[derive(Debug, Clone)]
pub struct F0Track {
    pub times: Vec<f64>,
    pub f0: Vec<f64>,
    pub voiced: Vec<bool>,
    pub rms: Vec<f64>,
    pub hop: f64,
}

impl F0Track {
    pub fn frame_at(&self, t: f64) -> usize {
        if self.times.is_empty() {
            return 0;
        }
        let i = ((t - self.times[0]) / self.hop).round() as isize;
        i.clamp(0, (self.times.len() - 1) as isize) as usize
    }
}

#[derive(Debug, Clone)]
pub struct ToneClipInput {
    pub id: i64,
    pub word: String,
    pub start_time: f64,
    pub end_time: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToneMeasurement {
    pub clip_id: i64,
    pub pitch: Option<f64>,
    pub pitch_start: Option<f64>,
    pub pitch_end: Option<f64>,
    pub movement: Option<f64>,
    pub loudness: Option<f64>,
    pub pace: Option<f64>,
    pub brightness: Option<f64>,
}

impl ToneMeasurement {
    pub fn as_array(&self) -> [Option<f64>; 7] {
        [
            self.pitch,
            self.pitch_start,
            self.pitch_end,
            self.movement,
            self.loudness,
            self.pace,
            self.brightness,
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToneCategorySummary {
    pub id: i64,
    pub name: String,
    pub centroid: Vec<f64>,
    pub size: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasureToneReport {
    pub measured: usize,
    pub failed_sources: usize,
    pub categories: Vec<ToneCategorySummary>,
}

#[derive(Clone, Copy, Default)]
struct Complex {
    re: f64,
    im: f64,
}

impl Complex {
    #[inline]
    fn new(re: f64, im: f64) -> Self {
        Self { re, im }
    }

    #[inline]
    fn conj(self) -> Self {
        Self {
            re: self.re,
            im: -self.im,
        }
    }

    #[inline]
    fn mul(self, rhs: Self) -> Self {
        Self {
            re: self.re * rhs.re - self.im * rhs.im,
            im: self.re * rhs.im + self.im * rhs.re,
        }
    }
}

struct Radix2Fft {
    n: usize,
    bitrev: Vec<usize>,
    twiddles_fwd: Vec<Complex>,
    twiddles_inv: Vec<Complex>,
}

impl Radix2Fft {
    fn new(n: usize) -> Self {
        debug_assert!(n.is_power_of_two() && n >= 2);
        let bits = n.trailing_zeros();
        let bitrev: Vec<usize> = (0..n)
            .map(|i| i.reverse_bits() >> (usize::BITS - bits))
            .collect();
        let mut twiddles_fwd = Vec::with_capacity(n / 2);
        let mut twiddles_inv = Vec::with_capacity(n / 2);
        let mut len = 2usize;
        while len <= n {
            let half = len / 2;
            let ang = -2.0 * PI / len as f64;
            for j in 0..half {
                let (sin, cos) = (ang * j as f64).sin_cos();
                twiddles_fwd.push(Complex::new(cos, sin));
                twiddles_inv.push(Complex::new(cos, -sin));
            }
            len <<= 1;
        }
        Self {
            n,
            bitrev,
            twiddles_fwd,
            twiddles_inv,
        }
    }

    fn transform(&self, buf: &mut [Complex], invert: bool) {
        debug_assert_eq!(buf.len(), self.n);
        for (i, &rev) in self.bitrev.iter().enumerate() {
            if i < rev {
                buf.swap(i, rev);
            }
        }
        let twiddles = if invert {
            &self.twiddles_inv
        } else {
            &self.twiddles_fwd
        };
        let mut len = 2usize;
        let mut tw_base = 0usize;
        while len <= self.n {
            let half = len / 2;
            for i in (0..self.n).step_by(len) {
                for j in 0..half {
                    let u = buf[i + j];
                    let v = buf[i + j + half].mul(twiddles[tw_base + j]);
                    buf[i + j] = Complex::new(u.re + v.re, u.im + v.im);
                    buf[i + j + half] = Complex::new(u.re - v.re, u.im - v.im);
                }
            }
            tw_base += half;
            len <<= 1;
        }
        if invert {
            let inv_n = 1.0 / self.n as f64;
            for c in buf.iter_mut() {
                c.re *= inv_n;
                c.im *= inv_n;
            }
        }
    }
}

#[inline]
pub fn hz_to_midi(f: f64) -> f64 {
    69.0 + 12.0 * (f / 440.0).log2()
}

fn median(values: &mut [f64]) -> f64 {
    debug_assert!(!values.is_empty());
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        0.5 * (values[mid - 1] + values[mid])
    }
}

fn median_filter(values: &[f64], width: usize) -> Vec<f64> {
    if values.len() < width || width <= 1 {
        return values.to_vec();
    }
    let pad = width / 2;
    let last = values.len() - 1;
    let mut out = Vec::with_capacity(values.len());
    let mut win = vec![0.0f64; width];
    for i in 0..values.len() {
        for (k, slot) in win.iter_mut().enumerate().take(width) {
            let idx = (i as isize + k as isize - pad as isize).clamp(0, last as isize) as usize;
            *slot = values[idx];
        }
        out.push(median(&mut win));
    }
    out
}

/// Frame-by-frame pitch estimation via YIN (`ytp-machine/app/ytpmv/pitch.py`).
pub fn track_f0(samples: &[f32], sr: u32) -> F0Track {
    let sr_f = sr as f64;
    let w = ((FRAME_SEC * sr_f) as usize).max(4);
    let hop = ((HOP_SEC * sr_f) as usize).max(1);
    let tmin = ((sr_f / FMAX_HZ) as usize).max(2);
    let tmax = ((sr_f / FMIN_HZ).ceil() as usize).max(tmin + 2);
    let l = w + tmax;

    let mut x = Vec::with_capacity(samples.len().max(l));
    x.extend(samples.iter().map(|&v| v as f64));
    if x.len() < l {
        x.resize(l, 0.0);
    }

    let n = 1 + (x.len() - l) / hop;
    let nfft = (l + w).next_power_of_two();
    let fft = Radix2Fft::new(nfft);

    let mut fft_buf = vec![Complex::default(); nfft];
    let mut prod_buf = vec![Complex::default(); nfft];
    let mut cs = vec![0.0f64; l + 1];
    let mut d = vec![0.0f64; tmax + 1];
    let mut cmnd = vec![1.0f64; tmax + 1];
    let mut ncc = vec![0.0f64; tmax + 1];

    let mut f0 = Vec::with_capacity(n);
    let mut ap = Vec::with_capacity(n);
    let mut rms = Vec::with_capacity(n);

    for frame_idx in 0..n {
        let start = frame_idx * hop;
        let frame = &x[start..start + l];

        // Pack frame[:w] in real and frame[:l] in imag to compute both spectra in one FFT.
        for c in fft_buf.iter_mut() {
            *c = Complex::default();
        }
        for i in 0..l {
            let a = if i < w { frame[i] } else { 0.0 };
            fft_buf[i] = Complex::new(a, frame[i]);
        }
        fft.transform(&mut fft_buf, false);

        for k in 0..nfft {
            let nk = (nfft - k) & (nfft - 1);
            let zk = fft_buf[k];
            let znk_c = fft_buf[nk].conj();
            let a_k = Complex::new(0.5 * (zk.re + znk_c.re), 0.5 * (zk.im + znk_c.im));
            let b_k = Complex::new(0.5 * (zk.im - znk_c.im), -0.5 * (zk.re - znk_c.re));
            prod_buf[k] = a_k.conj().mul(b_k);
        }
        fft.transform(&mut prod_buf, true);

        cs[0] = 0.0;
        for i in 0..l {
            cs[i + 1] = cs[i] + frame[i] * frame[i];
        }
        let e0 = cs[w];
        d[0] = 0.0;
        cmnd[0] = 1.0;
        ncc[0] = 0.0;
        let mut cumsum = 0.0f64;
        for tau in 1..=tmax {
            let etau = cs[tau + w] - cs[tau];
            let acf = prod_buf[tau].re;
            let diff = (e0 + etau - 2.0 * acf).max(0.0);
            d[tau] = diff;
            cumsum += diff;
            cmnd[tau] = diff * tau as f64 / cumsum.max(1e-12);
            ncc[tau] = acf / (e0 * etau).max(1e-20).sqrt();
        }

        let mut chosen_tau = tmin;
        if let Some(rel) = (tmin..tmax).position(|tau| cmnd[tau] < YIN_THRESH) {
            let mut t = tmin + rel;
            while t + 1 < tmax && cmnd[t + 1] < cmnd[t] {
                t += 1;
            }
            chosen_tau = t;
        } else {
            let mut best = f64::INFINITY;
            for (tau, &val) in cmnd.iter().enumerate().take(tmax).skip(tmin) {
                if val < best {
                    best = val;
                    chosen_tau = tau;
                }
            }
        }
        let aperiodicity = cmnd[chosen_tau];

        let lo = chosen_tau.saturating_sub(2).max(tmin);
        let hi = (chosen_tau + 2).min(tmax - 1);
        let mut peak_tau = lo;
        for tau in (lo + 1)..=hi {
            if ncc[tau] > ncc[peak_tau] {
                peak_tau = tau;
            }
        }
        let a = ncc[peak_tau - 1];
        let b = ncc[peak_tau];
        let c = ncc[(peak_tau + 1).min(tmax)];
        let den = a - 2.0 * b + c;
        let shift = if den.abs() > 1e-12 && den != 0.0 {
            (0.5 * (a - c) / den).clamp(-1.0, 1.0)
        } else {
            0.0
        };

        f0.push(sr_f / (peak_tau as f64 + shift));
        ap.push(aperiodicity);
        rms.push((e0 / w as f64).sqrt());
    }

    let rms_max = rms.iter().copied().fold(0.0f64, f64::max);
    let loud_thresh = (SILENCE * rms_max).max(1e-4);
    let mut voiced: Vec<bool> = rms
        .iter()
        .zip(&ap)
        .map(|(&r, &a)| r > loud_thresh && a < APERIODIC)
        .collect();

    // Suppress isolated <3-frame voiced islands.
    let mut i = 0;
    while i < voiced.len() {
        if voiced[i] {
            let mut j = i;
            while j < voiced.len() && voiced[j] {
                j += 1;
            }
            if j - i < 3 {
                voiced[i..j].fill(false);
            }
            i = j;
        } else {
            i += 1;
        }
    }

    let mut voiced_f0: Vec<f64> = f0
        .iter()
        .zip(&voiced)
        .filter_map(|(&v, &ok)| ok.then_some(v))
        .collect();
    if !voiced_f0.is_empty() {
        let med = median(&mut voiced_f0);
        for v in f0.iter_mut() {
            if *v > 1.8 * med {
                *v *= 0.5;
            }
            if *v < 0.55 * med {
                *v *= 2.0;
            }
        }
        let voiced_vals: Vec<f64> = f0
            .iter()
            .zip(&voiced)
            .filter_map(|(&v, &ok)| ok.then_some(v))
            .collect();
        let smoothed = median_filter(&voiced_vals, 5);
        let mut s_idx = 0;
        for (dst, &ok) in f0.iter_mut().zip(&voiced) {
            if ok {
                *dst = smoothed[s_idx];
                s_idx += 1;
            }
        }
    }

    let times = (0..n)
        .map(|idx| (idx as f64 * hop as f64 + w as f64 * 0.5) / sr_f)
        .collect();

    F0Track {
        times,
        f0,
        voiced,
        rms,
        hop: HOP_SEC,
    }
}

/// Measure prosody/tone features for each clip inside one 16 kHz mono recording.
pub fn measure_source_samples(
    samples: &[f32],
    clips: &[ToneClipInput],
    phones: impl Fn(&str) -> usize,
) -> Vec<ToneMeasurement> {
    let track = track_f0(samples, SR);
    let mut ref_rms: Vec<f64> = track
        .rms
        .iter()
        .zip(&track.voiced)
        .filter_map(|(&r, &v)| v.then_some(r))
        .collect();
    if ref_rms.is_empty() {
        ref_rms = track.rms.clone();
    }
    let ref_db = if ref_rms.is_empty() {
        20.0 * 1e-9f64.log10()
    } else {
        20.0 * (median(&mut ref_rms) + 1e-9).log10()
    };

    let min_samples = (SR as usize) / 50;
    let mut out = Vec::with_capacity(clips.len());
    let mut fft_cache: HashMap<usize, Radix2Fft> = HashMap::new();

    for clip in clips {
        let s = clip.start_time;
        let e = clip.end_time;
        if !s.is_finite() || !e.is_finite() || s < 0.0 || e <= s {
            continue;
        }
        let a = ((s * SR as f64) as usize).min(samples.len());
        let b = ((e * SR as f64) as usize).min(samples.len());
        if b <= a || b - a < min_samples {
            continue;
        }
        let seg = &samples[a..b];

        let mut semis = Vec::new();
        if !track.times.is_empty() {
            let lo = track.frame_at(s);
            let hi = (track.frame_at(e) + 1).min(track.times.len());
            for idx in lo..hi {
                if track.voiced[idx] && track.f0[idx] > 0.0 {
                    semis.push(hz_to_midi(track.f0[idx]));
                }
            }
        }

        let (pitch, pitch_start, pitch_end, movement) = if semis.len() >= 3 {
            let edge = EDGE_FRAMES.min(semis.len());
            let mut all = semis.clone();
            let p = median(&mut all);
            let mut head = semis[..edge].to_vec();
            let p_start = median(&mut head);
            let mut tail = semis[semis.len() - edge..].to_vec();
            let p_end = median(&mut tail);
            let mean = semis.iter().sum::<f64>() / semis.len() as f64;
            let var = semis
                .iter()
                .map(|&v| {
                    let d = v - mean;
                    d * d
                })
                .sum::<f64>()
                / semis.len() as f64;
            (Some(p), Some(p_start), Some(p_end), Some(var.sqrt()))
        } else {
            (None, None, None, None)
        };

        let mean_sq = seg
            .iter()
            .map(|&v| {
                let d = v as f64;
                d * d
            })
            .sum::<f64>()
            / seg.len() as f64;
        let loudness = 20.0 * (mean_sq.sqrt() + 1e-9).log10() - ref_db;

        let n_phones = phones(&clip.word);
        let denom = if n_phones > 0 {
            n_phones
        } else {
            (clip.word.chars().count() / 3).max(1)
        };
        let pace = (e - s) / denom as f64;

        // Hann window * seg -> FFT power ratio above BRIGHT_HZ.
        let nfft = seg.len().next_power_of_two().max(64);
        let fft = fft_cache
            .entry(nfft)
            .or_insert_with(|| Radix2Fft::new(nfft));
        let mut buf = vec![Complex::default(); nfft];
        let seg_m1 = (seg.len().saturating_sub(1)).max(1) as f64;
        for (i, &sample) in seg.iter().enumerate() {
            let hann = if seg.len() == 1 {
                1.0
            } else {
                0.5 * (1.0 - (2.0 * PI * i as f64 / seg_m1).cos())
            };
            buf[i] = Complex::new(sample as f64 * hann, 0.0);
        }
        fft.transform(&mut buf, false);
        let half = nfft / 2;
        let mut total_pow = 1e-12f64;
        let mut bright_pow = 0.0f64;
        for (bin, &c) in buf.iter().enumerate().take(half + 1) {
            let p = c.re * c.re + c.im * c.im;
            total_pow += p;
            let freq = bin as f64 * SR as f64 / nfft as f64;
            if freq >= BRIGHT_HZ {
                bright_pow += p;
            }
        }
        let brightness = 10.0 * (bright_pow / total_pow + 1e-9).log10();

        out.push(ToneMeasurement {
            clip_id: clip.id,
            pitch,
            pitch_start,
            pitch_end,
            movement,
            loudness: Some(loudness),
            pace: Some(pace),
            brightness: Some(brightness),
        });
    }

    out
}

#[inline]
fn scaled(feature_idx: usize, v: f64) -> f64 {
    if feature_idx == 5 {
        v.max(1e-3).ln()
    } else {
        v
    }
}

/// Mean and spread (`std`, floored at `1e-6`) of each feature across the corpus.
pub fn compute_statistics(rows: &[ToneMeasurement]) -> HashMap<String, [f64; 2]> {
    let mut stats = HashMap::with_capacity(FEATURES.len());
    for (idx, &name) in FEATURES.iter().enumerate() {
        let mut vals = Vec::with_capacity(rows.len());
        for row in rows {
            if let Some(v) = row.as_array()[idx] {
                if v.is_finite() {
                    vals.push(scaled(idx, v));
                }
            }
        }
        let pair = if vals.len() < 2 {
            [0.0, 1.0]
        } else {
            let mean = vals.iter().sum::<f64>() / vals.len() as f64;
            let var = vals
                .iter()
                .map(|&v| {
                    let d = v - mean;
                    d * d
                })
                .sum::<f64>()
                / vals.len() as f64;
            [mean, var.sqrt().max(1e-6)]
        };
        stats.insert(name.to_string(), pair);
    }
    if let Some(&pitch_stats) = stats.get("pitch") {
        stats.insert("pitch_start".to_string(), pitch_stats);
        stats.insert("pitch_end".to_string(), pitch_stats);
    }
    stats
}

/// Convert one measurement row into standardized z-scores capped to `[-3, 3]`.
pub fn standardize(
    row: &ToneMeasurement,
    stats: &HashMap<String, [f64; 2]>,
) -> [Option<f64>; 7] {
    let raw = row.as_array();
    let mut out = [None; 7];
    for (idx, &name) in FEATURES.iter().enumerate() {
        if let Some(v) = raw[idx] {
            if v.is_finite() {
                let [mean, std] = stats.get(name).copied().unwrap_or([0.0, 1.0]);
                let z = (scaled(idx, v) - mean) / std.max(1e-6);
                out[idx] = Some(z.clamp(-CAP, CAP));
            }
        }
    }
    out
}

fn shape_vec(z: &[Option<f64>; 7]) -> [f64; 5] {
    let mut out = [0.0f64; 5];
    for (dst_idx, &src_idx) in SHAPE_FEATURES.iter().enumerate() {
        out[dst_idx] = z[src_idx].unwrap_or(0.0);
    }
    out
}

#[inline]
fn sq_dist(a: &[f64; 5], b: &[f64; 5]) -> f64 {
    let mut s = 0.0;
    for i in 0..5 {
        let d = a[i] - b[i];
        s += d * d;
    }
    s
}

/// Seeded k-means++ over the 5 delivery features; returns `(labels, centroids)`
/// sorted by descending cluster size.
pub fn categorise(
    zs: &[[Option<f64>; 7]],
    k: Option<usize>,
    seed: u64,
) -> (Vec<usize>, Vec<[f64; 5]>) {
    let n = zs.len();
    if n == 0 {
        return (Vec::new(), Vec::new());
    }
    let points: Vec<[f64; 5]> = zs.iter().map(shape_vec).collect();
    let mut k = k.unwrap_or_else(|| (n / PER_CATEGORY).clamp(2, CATEGORIES));
    k = k.clamp(1, n);

    let mut rng = StdRng::seed_from_u64(seed);
    let mut centres = Vec::with_capacity(k);
    centres.push(points[rng.gen_range(0..n)]);
    let mut min_d = vec![f64::INFINITY; n];

    for _ in 1..k {
        let last = centres[centres.len() - 1];
        let mut total = 0.0f64;
        for (i, p) in points.iter().enumerate() {
            let d = sq_dist(p, &last);
            if d < min_d[i] {
                min_d[i] = d;
            }
            total += min_d[i];
        }
        let chosen = if total > 0.0 {
            let mut r = rng.gen::<f64>() * total;
            let mut idx = n - 1;
            for (i, &d) in min_d.iter().enumerate() {
                if r <= d {
                    idx = i;
                    break;
                }
                r -= d;
            }
            idx
        } else {
            rng.gen_range(0..n)
        };
        centres.push(points[chosen]);
    }

    let mut labels = vec![0usize; n];
    for _ in 0..100 {
        let mut sums = vec![[0.0f64; 5]; k];
        let mut counts = vec![0usize; k];
        for (i, p) in points.iter().enumerate() {
            let mut best_j = 0;
            let mut best_d = f64::INFINITY;
            for (j, c) in centres.iter().enumerate() {
                let d = sq_dist(p, c);
                if d < best_d {
                    best_d = d;
                    best_j = j;
                }
            }
            labels[i] = best_j;
            counts[best_j] += 1;
            for dim in 0..5 {
                sums[best_j][dim] += p[dim];
            }
        }
        let mut converged = true;
        for j in 0..k {
            if counts[j] == 0 {
                continue;
            }
            let inv = 1.0 / counts[j] as f64;
            for dim in 0..5 {
                let next = sums[j][dim] * inv;
                let prev = centres[j][dim];
                if (next - prev).abs() > 1e-8 + 1e-5 * prev.abs() {
                    converged = false;
                }
                centres[j][dim] = next;
            }
        }
        if converged {
            break;
        }
    }

    let mut counts = vec![0usize; k];
    for (i, p) in points.iter().enumerate() {
        let mut best_j = 0;
        let mut best_d = f64::INFINITY;
        for (j, c) in centres.iter().enumerate() {
            let d = sq_dist(p, c);
            if d < best_d {
                best_d = d;
                best_j = j;
            }
        }
        labels[i] = best_j;
        counts[best_j] += 1;
    }

    let mut order: Vec<usize> = (0..k).collect();
    order.sort_by(|&a, &b| counts[b].cmp(&counts[a]).then(a.cmp(&b)));
    let mut rank = vec![0usize; k];
    for (new_idx, &old_idx) in order.iter().enumerate() {
        rank[old_idx] = new_idx;
    }

    let sorted_labels = labels.into_iter().map(|l| rank[l]).collect();
    let sorted_centres = order.into_iter().map(|old| centres[old]).collect();
    (sorted_labels, sorted_centres)
}

const SHAPE_WORDS: [(&str, &str); 5] = [
    ("high", "low"),
    ("lively", "flat"),
    ("loud", "soft"),
    ("slow", "quick"),
    ("bright", "dark"),
];

/// Human-readable category summary built from up to 3 standout centroid axes.
pub fn category_name(centroid: &[f64; 5]) -> String {
    let mut parts: Vec<(f64, &'static str)> = centroid
        .iter()
        .zip(SHAPE_WORDS)
        .filter_map(|(&v, (pos, neg))| {
            let av = v.abs();
            if av >= 0.5 {
                Some((av, if v > 0.0 { pos } else { neg }))
            } else {
                None
            }
        })
        .collect();
    if parts.is_empty() {
        return "even".to_string();
    }
    parts.sort_by(|a, b| b.0.total_cmp(&a.0));
    parts
        .into_iter()
        .take(3)
        .map(|(_, w)| w)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Decode one source media file at `sr` Hz mono `f32le` using `ffmpeg`.
pub fn decode_audio_ffmpeg(path: &Path, sr: u32) -> Result<Vec<f32>> {
    let out = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-threads",
            "2",
            "-filter_threads",
            "2",
            "-i",
        ])
        .arg(path)
        .args([
            "-vn",
            "-ac",
            "1",
            "-ar",
            &sr.to_string(),
            "-threads",
            "2",
            "-f",
            "f32le",
            "-",
        ])
        .output()
        .map_err(|e| Error::internal(format!("ffmpeg unavailable: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail: String = stderr
            .chars()
            .rev()
            .take(400)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        return Err(Error::invalid(format!("ffmpeg failed: {tail}")));
    }
    let samples = out
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| f32::from_le_bytes(c))
        .collect();
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_wave(freq_hz: f64, sr: u32, start_s: f64, dur_s: f64, amp: f32) -> Vec<f32> {
        let n = (dur_s * sr as f64) as usize;
        (0..n)
            .map(|i| {
                let t = start_s + i as f64 / sr as f64;
                amp * (2.0 * PI * freq_hz * t).sin() as f32
            })
            .collect()
    }

    #[test]
    fn fft_cross_correlation_matches_naive() {
        let w = 640usize;
        let l = 907usize;
        let tmax = 267usize;
        let nfft = (l + w).next_power_of_two();
        let fft = Radix2Fft::new(nfft);
        let mut frame = vec![0.0f64; l];
        for (i, x) in frame.iter_mut().enumerate() {
            *x = ((i as f64 * 0.13).sin() + 0.5 * (i as f64 * 0.41).cos()) * 0.4;
        }
        let mut buf = vec![Complex::default(); nfft];
        let mut prod = vec![Complex::default(); nfft];
        for i in 0..l {
            let a = if i < w { frame[i] } else { 0.0 };
            buf[i] = Complex::new(a, frame[i]);
        }
        fft.transform(&mut buf, false);
        for k in 0..nfft {
            let nk = (nfft - k) & (nfft - 1);
            let zk = buf[k];
            let znk_c = buf[nk].conj();
            let a_k = Complex::new(0.5 * (zk.re + znk_c.re), 0.5 * (zk.im + znk_c.im));
            let b_k = Complex::new(0.5 * (zk.im - znk_c.im), -0.5 * (zk.re - znk_c.re));
            prod[k] = a_k.conj().mul(b_k);
        }
        fft.transform(&mut prod, true);

        for tau in [0, 1, 37, 150, tmax] {
            let naive: f64 = (0..w).map(|j| frame[j] * frame[j + tau]).sum();
            assert!(
                (prod[tau].re - naive).abs() < 1e-8,
                "tau={tau}: fft={}, naive={naive}",
                prod[tau].re
            );
        }
    }

    #[test]
    fn yin_tracks_synthetic_pitch_and_measures_tone() {
        // Build 1.2s audio: 0.0..0.4 low 150Hz quiet, 0.4..0.8 silent, 0.8..1.2 high 300Hz bright/loud
        let mut samples = vec![0.0f32; SR as usize * 2];
        let low = sine_wave(140.0, SR, 0.0, 0.5, 0.25);
        samples[..low.len()].copy_from_slice(&low);
        for i in 0..(0.5 * SR as f64) as usize {
            let t = i as f64 / SR as f64;
            let hi = (2.0 * PI * 220.0 * t).sin() + 0.12 * (2.0 * PI * 2200.0 * t).sin();
            samples[(1.0 * SR as f64) as usize + i] = 0.5 * hi as f32;
        }

        let clips = vec![
            ToneClipInput {
                id: 1,
                word: "low".into(),
                start_time: 0.05,
                end_time: 0.45,
            },
            ToneClipInput {
                id: 2,
                word: "high".into(),
                start_time: 1.05,
                end_time: 1.45,
            },
        ];
        let measured = measure_source_samples(&samples, &clips, |_| 2);
        assert_eq!(measured.len(), 2);

        let p1 = measured[0].pitch.expect("clip 1 pitch");
        let p2 = measured[1].pitch.expect("clip 2 pitch");
        assert!((p1 - hz_to_midi(140.0)).abs() < 0.3, "p1={p1}");
        assert!((p2 - hz_to_midi(220.0)).abs() < 0.3, "p2={p2}");
        assert!(measured[1].brightness.unwrap() > measured[0].brightness.unwrap() + 10.0);
        assert!(measured[1].loudness.unwrap() > measured[0].loudness.unwrap());

        let stats = compute_statistics(&measured);
        assert_eq!(stats["pitch"], stats["pitch_start"]);
        assert_eq!(stats["pitch"], stats["pitch_end"]);

        let zs: Vec<_> = measured.iter().map(|r| standardize(r, &stats)).collect();
        let (labels, centres) = categorise(&zs, Some(2), 0);
        assert_eq!(labels.len(), 2);
        assert_ne!(labels[0], labels[1]);
        assert_eq!(centres.len(), 2);
    }

    #[test]
    fn category_naming_picks_standout_axes() {
        assert_eq!(category_name(&[0.1, -0.2, 0.0, 0.4, -0.49]), "even");
        assert_eq!(
            category_name(&[1.2, -0.8, 0.6, 0.0, 2.1]),
            "bright, high, flat"
        );
    }
}
