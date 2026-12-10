//! Non-verbal burst detection (`click`, `spew`, or custom label) in inter-word
//! gaps, matching `ytp-machine/scripts/find_noises.py`.

use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};
use ytp_core::{Error, Result};

pub const SR: u32 = 16_000;
const MIN_GAP_SEC: f64 = 0.14;
const PEAK_FLOOR: f64 = 550.0;
const WIN_SEC: f64 = 0.01;
const CLICK_MAX_SEC: f64 = 0.18;
const MIN_BURST_SEC: f64 = 0.03;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NoiseDetection {
    pub word: String,
    pub start_time: f64,
    pub end_time: f64,
    pub peak: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NoiseSourceReport {
    pub source_id: i64,
    pub found: usize,
    pub clicks: usize,
    pub spews: usize,
    pub noises: Vec<NoiseDetection>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FindNoisesReport {
    pub total: usize,
    pub applied: bool,
    pub sources: Vec<NoiseSourceReport>,
}

#[inline]
fn round4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

/// Detect `(abs_start, abs_end, peak)` energetic bursts in an `int16`-scaled
/// 16 kHz mono audio slice starting at `g_start` seconds.
pub fn bursts_in_slice(samples_s16: &[f32], g_start: f64) -> Vec<(f64, f64, f64)> {
    let win = (WIN_SEC * SR as f64) as usize;
    if samples_s16.len() < win || win == 0 {
        return Vec::new();
    }

    let mut env = Vec::with_capacity(samples_s16.len().div_ceil(win));
    let mut env_max = 0.0f64;
    for chunk in samples_s16.chunks(win) {
        let sum_sq: f64 = chunk
            .iter()
            .map(|&v| {
                let d = v as f64;
                d * d
            })
            .sum();
        let rms = (sum_sq / chunk.len() as f64).sqrt();
        if rms > env_max {
            env_max = rms;
        }
        env.push(rms);
    }

    if env.is_empty() || env_max < PEAK_FLOOR {
        return Vec::new();
    }

    let thr = (PEAK_FLOOR * 0.6).max(env_max * 0.30);
    let sustain = thr * 0.6;
    let mut bursts = Vec::new();
    let mut i = 0;
    while i < env.len() {
        if env[i] >= thr {
            let mut j = i;
            let mut peak = 0.0f64;
            while j < env.len() && env[j] >= sustain {
                if env[j] > peak {
                    peak = env[j];
                }
                j += 1;
            }
            let a = g_start + i.saturating_sub(1) as f64 * WIN_SEC;
            let b = g_start + (j + 1).min(env.len()) as f64 * WIN_SEC;
            if peak >= PEAK_FLOOR && (b - a) >= MIN_BURST_SEC {
                bursts.push((a, b, peak));
            }
            i = j;
        } else {
            i += 1;
        }
    }
    bursts
}

/// Scan gaps before, between, and after sorted `word_spans` `(start_time, end_time)`
/// inside `samples_s16` (16 kHz mono on `int16` amplitude scale).
pub fn detect_noises_in_gaps(
    samples_s16: &[f32],
    word_spans: &[(f64, f64)],
    label: Option<&str>,
    min_dur: f64,
) -> Vec<NoiseDetection> {
    if samples_s16.is_empty() || word_spans.len() < 2 {
        return Vec::new();
    }
    let end = samples_s16.len() as f64 / SR as f64;

    let mut gaps = Vec::with_capacity(word_spans.len() + 1);
    gaps.push((0.0, word_spans[0].0 - 0.02));
    for w in word_spans.windows(2) {
        gaps.push((w[0].1 + 0.02, w[1].0 - 0.02));
    }
    if end > word_spans[word_spans.len() - 1].1 {
        gaps.push((word_spans[word_spans.len() - 1].1 + 0.02, end));
    }

    let custom = label.map(str::trim).filter(|s| !s.is_empty());
    let mut out = Vec::new();
    for (g_start, g_end) in gaps {
        if g_end - g_start < MIN_GAP_SEC {
            continue;
        }
        let s_idx = ((g_start.max(0.0)) * SR as f64) as usize;
        let e_idx = ((g_end.max(0.0)) * SR as f64) as usize;
        let s_idx = s_idx.min(samples_s16.len());
        let e_idx = e_idx.min(samples_s16.len());
        if e_idx <= s_idx {
            continue;
        }
        for (st, en, peak) in bursts_in_slice(&samples_s16[s_idx..e_idx], g_start.max(0.0)) {
            let dur = en - st;
            if dur < min_dur {
                continue;
            }
            let word = match custom {
                Some(l) => l.to_string(),
                None if dur < CLICK_MAX_SEC => "click".to_string(),
                None => "spew".to_string(),
            };
            out.push(NoiseDetection {
                word,
                start_time: round4(st),
                end_time: round4(en),
                peak,
            });
        }
    }
    out
}

/// Decode one source media file at `sr` Hz mono `s16le` scaled as `i16 as f32` using `ffmpeg`.
pub fn decode_s16_as_f32_ffmpeg(path: &Path, sr: u32) -> Result<Vec<f32>> {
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
            "s16le",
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
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| i16::from_le_bytes(c) as f32)
        .collect();
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_clicks_and_spews_in_gaps() {
        // Total 3.0s audio @ 16kHz (`int16` scale).
        // Words: [0.3..0.6] and [1.5..1.8].
        // Gap 0.62..1.48: short 80ms burst at 0.90..0.98 ("click").
        // Gap 1.82..3.00: long 320ms burst at 2.10..2.42 ("spew").
        let mut samples = vec![0.0f32; SR as usize * 3];
        let fill = |buf: &mut [f32], s_sec: f64, e_sec: f64, amp: f32| {
            let a = (s_sec * SR as f64) as usize;
            let b = (e_sec * SR as f64) as usize;
            for (i, slot) in buf.iter_mut().enumerate().take(b).skip(a) {
                *slot = amp * ((i as f32 * 0.25).sin());
            }
        };
        fill(&mut samples, 0.90, 0.98, 4000.0);
        fill(&mut samples, 2.10, 2.42, 4500.0);

        let noises = detect_noises_in_gaps(&samples, &[(0.3, 0.6), (1.5, 1.8)], None, 0.0);
        assert_eq!(noises.len(), 2, "noises={noises:?}");
        assert_eq!(noises[0].word, "click");
        assert!(noises[0].start_time >= 0.88 && noises[0].end_time <= 1.01);
        assert_eq!(noises[1].word, "spew");
        assert!(noises[1].start_time >= 2.08 && noises[1].end_time <= 2.45);
    }
}
