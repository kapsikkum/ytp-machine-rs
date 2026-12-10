//! Reference clip resolution, automatic corpus mining, WAV decoding, and noise clip lookup.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{Connection, Row};
use ytp_corpus::data::resolve_in;

use crate::SAMPLE_RATE;

/// Resolved reference audio clip and optional transcript for voice cloning.
#[derive(Debug, Clone)]
pub struct RefClip {
    pub tone: String,
    pub wav_path: PathBuf,
    pub transcript: Option<String>,
}

#[derive(Debug, Clone)]
struct WordRow {
    source_id: i64,
    word: String,
    start_time: f64,
    end_time: f64,
    source_file: String,
}

fn block_on_sync<F, T>(fut: F) -> Result<T>
where
    F: std::future::Future<Output = Result<T>>,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        Ok(handle.block_on(fut)?)
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("failed to build temporary tokio runtime")?;
        rt.block_on(fut)
    }
}

fn lookup_ref_text(voice_manifest: Option<&Value>, tone: &str, wav_stem: &str) -> Option<String> {
    let refs = voice_manifest?.get("refs")?.as_object()?;
    let candidates = [
        tone.to_string(),
        tone.strip_prefix("ref_").unwrap_or(tone).to_string(),
        wav_stem.to_string(),
        wav_stem.strip_prefix("ref_").unwrap_or(wav_stem).to_string(),
        "auto".to_string(),
    ];
    for key in candidates {
        if let Some(entry) = refs.get(&key) {
            if let Some(txt) = entry
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(txt.to_string());
            }
            if let Some(txt) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(txt.to_string());
            }
        }
    }
    None
}

/// Resolve an existing reference WAV in `<corpus_dir>/voice/refs/`, or automatically
/// mine a clean 4–8s utterance from `<corpus_dir>/corpus.db` into `voice/refs/ref_auto.wav`.
pub fn resolve_ref_clip(
    corpus_dir: &Path,
    voice_manifest: Option<&Value>,
    requested_tone: &str,
    ffmpeg: &Path,
) -> Result<RefClip> {
    let refs_dir = corpus_dir.join("voice").join("refs");
    let raw_tone = requested_tone.trim().to_ascii_lowercase();
    let tone = if raw_tone.is_empty() {
        "auto".to_string()
    } else {
        raw_tone
    };
    let clean_tone = tone.strip_prefix("ref_").unwrap_or(&tone);

    let direct_candidates = [
        refs_dir.join(format!("ref_{clean_tone}.wav")),
        refs_dir.join(format!("{tone}.wav")),
        refs_dir.join("ref_auto.wav"),
    ];

    for path in direct_candidates {
        if path.is_file() {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("auto")
                .to_string();
            let transcript = lookup_ref_text(voice_manifest, clean_tone, &stem);
            return Ok(RefClip {
                tone: stem,
                wav_path: path,
                transcript,
            });
        }
    }

    // Fallback to any *.wav in voice/refs/
    if let Ok(rd) = std::fs::read_dir(&refs_dir) {
        let mut wavs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|x| x.to_str())
                        .is_some_and(|x| x.eq_ignore_ascii_case("wav"))
            })
            .collect();
        wavs.sort();
        if let Some(path) = wavs.into_iter().next() {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("auto")
                .to_string();
            let transcript = lookup_ref_text(voice_manifest, clean_tone, &stem);
            return Ok(RefClip {
                tone: stem,
                wav_path: path,
                transcript,
            });
        }
    }

    // No reference WAV exists yet — auto-mine from corpus.db
    mine_ref_clip_from_corpus(corpus_dir, &refs_dir, ffmpeg)
}

async fn load_word_rows(db_path: &Path) -> Result<Vec<WordRow>> {
    let opts = SqliteConnectOptions::new()
        .filename(db_path)
        .read_only(true);
    let mut conn = SqliteConnection::connect_with(&opts)
        .await
        .with_context(|| format!("failed to open corpus db {}", db_path.display()))?;

    // Optional sources map (id -> filename) as fallback if word_clips.source_file is empty.
    let mut source_files: HashMap<i64, String> = HashMap::new();
    if let Ok(rows) = sqlx::query("SELECT id, filename FROM sources")
        .fetch_all(&mut conn)
        .await
    {
        for r in rows {
            if let (Ok(id), Ok(fname)) = (r.try_get::<i64, _>(0), r.try_get::<String, _>(1)) {
                source_files.insert(id, fname);
            }
        }
    }

    let rows = sqlx::query(
        "SELECT source_id, word, start_time, end_time, source_file \
         FROM word_clips \
         ORDER BY source_id, start_time",
    )
    .fetch_all(&mut conn)
    .await
    .context("failed to query word_clips from corpus.db")?;

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let Ok(source_id) = r.try_get::<i64, _>(0) else {
            continue;
        };
        let Ok(word) = r.try_get::<String, _>(1) else {
            continue;
        };
        let Ok(start_time) = r.try_get::<f64, _>(2) else {
            continue;
        };
        let Ok(end_time) = r.try_get::<f64, _>(3) else {
            continue;
        };
        let mut source_file = r.try_get::<String, _>(4).unwrap_or_default();
        if source_file.is_empty() {
            if let Some(f) = source_files.get(&source_id) {
                source_file = f.clone();
            }
        }
        if !word.trim().is_empty() && end_time > start_time && !source_file.is_empty() {
            out.push(WordRow {
                source_id,
                word: word.trim().to_string(),
                start_time,
                end_time,
                source_file,
            });
        }
    }
    let _ = conn.close().await;
    Ok(out)
}

#[derive(Debug, Clone)]
struct CandidateSpan {
    source_path: PathBuf,
    start: f64,
    end: f64,
    transcript: String,
    score: f64,
}

fn select_best_utterance(corpus_dir: &Path, rows: &[WordRow]) -> Option<CandidateSpan> {
    if rows.is_empty() {
        return None;
    }

    // Cache resolved source_file paths so we don't stat disk repeatedly.
    let mut resolved_cache: HashMap<&str, Option<PathBuf>> = HashMap::new();
    let mut best: Option<CandidateSpan> = None;

    // Group into contiguous runs per source_id (max inter-word gap <= 0.45s).
    let mut runs: Vec<&[WordRow]> = Vec::new();
    let mut run_start = 0usize;
    for i in 1..rows.len() {
        let same_src = rows[i].source_id == rows[i - 1].source_id
            && rows[i].source_file == rows[i - 1].source_file;
        let gap = rows[i].start_time - rows[i - 1].end_time;
        if !same_src || gap > 0.45 || gap < -0.15 {
            runs.push(&rows[run_start..i]);
            run_start = i;
        }
    }
    runs.push(&rows[run_start..]);

    // Pass 1: ideal 4.0..=8.0s window with >= 5 words. Pass 2: fallback 2.0..=10.0s with >= 2 words.
    for (min_dur, max_dur, min_words) in [(4.0, 8.0, 5usize), (2.0, 10.0, 2usize)] {
        for run in &runs {
            if run.len() < min_words {
                continue;
            }
            let src_key = run[0].source_file.as_str();
            let src_path = resolved_cache
                .entry(src_key)
                .or_insert_with(|| {
                    resolve_in(corpus_dir, src_key)
                        .filter(|p| p.is_file())
                        .or_else(|| {
                            let alt = corpus_dir.join("downloads").join(src_key);
                            alt.is_file().then_some(alt)
                        })
                })
                .clone();
            let Some(source_path) = src_path else {
                continue;
            };

            let mut j = 0usize;
            for i in 0..run.len() {
                if j < i {
                    j = i;
                }
                while j + 1 < run.len() && (run[j + 1].end_time - run[i].start_time) <= max_dur {
                    j += 1;
                }
                let word_count = j - i + 1;
                let dur = run[j].end_time - run[i].start_time;
                if dur < min_dur || dur > max_dur || word_count < min_words {
                    continue;
                }
                // Score: prefer duration near 6.0s and natural speech pace (~2.5 words/sec).
                let dur_penalty = (dur - 6.0).abs();
                let pace = word_count as f64 / dur;
                let pace_penalty = (pace - 2.6).abs();
                let score = 100.0 - dur_penalty * 8.0 - pace_penalty * 5.0;

                if best.as_ref().is_none_or(|b| score > b.score) {
                    let transcript = run[i..=j]
                        .iter()
                        .map(|w| w.word.as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    best = Some(CandidateSpan {
                        source_path: source_path.clone(),
                        start: (run[i].start_time - 0.05).max(0.0),
                        end: run[j].end_time + 0.08,
                        transcript,
                        score,
                    });
                }
            }
        }
        if best.is_some() {
            break;
        }
    }

    best
}

fn mine_ref_clip_from_corpus(
    corpus_dir: &Path,
    refs_dir: &Path,
    ffmpeg: &Path,
) -> Result<RefClip> {
    let db_path = corpus_dir.join("corpus.db");
    if !db_path.is_file() {
        bail!(
            "no reference WAV in {} and corpus database {} not found",
            refs_dir.display(),
            db_path.display()
        );
    }

    let rows = block_on_sync(load_word_rows(&db_path))?;
    let Some(best) = select_best_utterance(corpus_dir, &rows) else {
        bail!(
            "could not auto-mine a clean 4-8s reference clip from {} (no usable word_clips with audio files found)",
            db_path.display()
        );
    };

    std::fs::create_dir_all(refs_dir)?;
    let out_wav = refs_dir.join("ref_auto.wav");

    tracing::info!(
        source = %best.source_path.display(),
        start = best.start,
        end = best.end,
        out = %out_wav.display(),
        "auto-mining 24kHz mono reference clip from corpus"
    );

    let output = Command::new(ffmpeg)
        .args([
            "-y",
            "-v",
            "error",
            "-ss",
            &format!("{:.3}", best.start),
            "-to",
            &format!("{:.3}", best.end),
            "-i",
        ])
        .arg(&best.source_path)
        .args([
            "-vn",
            "-ac",
            "1",
            "-ar",
            &SAMPLE_RATE.to_string(),
            "-c:a",
            "pcm_s16le",
        ])
        .arg(&out_wav)
        .output()
        .with_context(|| format!("failed to run ffmpeg ({}) to mine ref clip", ffmpeg.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("ffmpeg failed extracting ref_auto.wav: {}", stderr.trim());
    }

    Ok(RefClip {
        tone: "auto".to_string(),
        wav_path: out_wav,
        transcript: Some(best.transcript),
    })
}

/// Decode any WAV file into 24 kHz mono `f32` samples in `[-1.0, 1.0]`.
pub fn load_wav_24k_mono(path: &Path, ffmpeg: &Path) -> Result<Vec<f32>> {
    if let Ok(mut reader) = hound::WavReader::open(path) {
        let spec = reader.spec();
        if spec.sample_rate == SAMPLE_RATE && spec.channels == 1 {
            let samples: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
                (hound::SampleFormat::Float, 32) => reader
                    .samples::<f32>()
                    .collect::<std::result::Result<Vec<_>, _>>()?,
                (hound::SampleFormat::Int, 16) => reader
                    .samples::<i16>()
                    .map(|s| s.map(|v| v as f32 / 32768.0))
                    .collect::<std::result::Result<Vec<_>, _>>()?,
                (hound::SampleFormat::Int, 24) => reader
                    .samples::<i32>()
                    .map(|s| s.map(|v| v as f32 / 8388608.0))
                    .collect::<std::result::Result<Vec<_>, _>>()?,
                (hound::SampleFormat::Int, 32) => reader
                    .samples::<i32>()
                    .map(|s| s.map(|v| v as f32 / 2147483648.0))
                    .collect::<std::result::Result<Vec<_>, _>>()?,
                _ => Vec::new(),
            };
            if !samples.is_empty() {
                return Ok(samples);
            }
        }
    }

    // Fallback: resample / downmix via ffmpeg to raw 24kHz mono f32le.
    let output = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(path)
        .args([
            "-vn",
            "-ac",
            "1",
            "-ar",
            &SAMPLE_RATE.to_string(),
            "-f",
            "f32le",
            "-",
        ])
        .output()
        .with_context(|| format!("failed to run ffmpeg to decode {}", path.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "ffmpeg failed decoding {}: {}",
            path.display(),
            stderr.trim()
        );
    }

    let bytes = output.stdout;
    let mut samples = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        samples.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    if samples.is_empty() {
        bail!("decoded audio from {} is empty", path.display());
    }
    Ok(samples)
}

async fn query_noise_clips(db_path: &Path, label: &str) -> Result<Vec<(String, f64, f64)>> {
    let opts = SqliteConnectOptions::new()
        .filename(db_path)
        .read_only(true);
    let mut conn = SqliteConnection::connect_with(&opts).await?;

    let rows = sqlx::query(
        "SELECT source_file, start_time, end_time FROM noise_clips WHERE LOWER(word) = LOWER(?)",
    )
    .bind(label)
    .fetch_all(&mut conn)
    .await
    .unwrap_or_default();

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        if let (Ok(sf), Ok(s), Ok(e)) = (
            r.try_get::<String, _>(0),
            r.try_get::<f64, _>(1),
            r.try_get::<f64, _>(2),
        ) {
            if e > s && !sf.is_empty() {
                out.push((sf, s, e));
            }
        }
    }
    let _ = conn.close().await;
    Ok(out)
}

/// Look up a corpus noise clip matching `label` and decode it at 24 kHz mono `f32`.
pub fn find_noise_clip(
    corpus_dir: &Path,
    label: &str,
    seed: u64,
    ffmpeg: &Path,
) -> Option<Vec<f32>> {
    let db_path = corpus_dir.join("corpus.db");
    if !db_path.is_file() {
        return None;
    }

    let labels: Vec<&str> = if label.eq_ignore_ascii_case("breath") {
        vec!["breath", "inhale", "sigh", "spew"]
    } else {
        vec![label]
    };

    let mut matches = Vec::new();
    for l in labels {
        if let Ok(found) = block_on_sync(query_noise_clips(&db_path, l)) {
            if !found.is_empty() {
                matches = found;
                break;
            }
        }
    }
    if matches.is_empty() {
        return None;
    }

    let idx = (seed as usize) % matches.len();
    let (source_file, start, end) = &matches[idx];
    let src_path = resolve_in(corpus_dir, source_file)
        .filter(|p| p.is_file())
        .or_else(|| {
            let alt = corpus_dir.join("downloads").join(source_file);
            alt.is_file().then_some(alt)
        })?;

    let output = Command::new(ffmpeg)
        .args([
            "-v",
            "error",
            "-ss",
            &format!("{:.3}", start),
            "-to",
            &format!("{:.3}", end),
            "-i",
        ])
        .arg(&src_path)
        .args([
            "-vn",
            "-ac",
            "1",
            "-ar",
            &SAMPLE_RATE.to_string(),
            "-f",
            "f32le",
            "-",
        ])
        .output()
        .ok()?;

    if !output.status.success() || output.stdout.len() < 4 {
        return None;
    }

    let mut samples = Vec::with_capacity(output.stdout.len() / 4);
    for chunk in output.stdout.chunks_exact(4) {
        samples.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(samples)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolve_existing_ref_wav_and_manifest_text() {
        let tmp = tempfile::tempdir().unwrap();
        let refs = tmp.path().join("voice/refs");
        std::fs::create_dir_all(&refs).unwrap();
        let wav = refs.join("ref_happy.wav");
        std::fs::write(&wav, b"RIFF").unwrap();

        let manifest = json!({
            "refs": {
                "happy": { "text": "Hello happy world!" }
            }
        });

        let clip = resolve_ref_clip(tmp.path(), Some(&manifest), "happy", Path::new("ffmpeg"))
            .unwrap();
        assert_eq!(clip.wav_path, wav);
        assert_eq!(clip.transcript.as_deref(), Some("Hello happy world!"));
    }

    #[test]
    fn select_best_utterance_picks_clean_4_to_8s_span() {
        let tmp = tempfile::tempdir().unwrap();
        let dl = tmp.path().join("downloads");
        std::fs::create_dir_all(&dl).unwrap();
        std::fs::write(dl.join("vid.mp4"), b"dummy").unwrap();

        let words = [
            "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
            "eleven", "twelve",
        ];
        let rows: Vec<WordRow> = words
            .iter()
            .enumerate()
            .map(|(i, w)| WordRow {
                source_id: 1,
                word: (*w).to_string(),
                start_time: i as f64 * 0.5,
                end_time: i as f64 * 0.5 + 0.45,
                source_file: "downloads/vid.mp4".to_string(),
            })
            .collect();

        let best = select_best_utterance(tmp.path(), &rows).unwrap();
        let dur = best.end - best.start;
        assert!((4.0..=8.5).contains(&dur), "unexpected dur {dur}");
        assert!(best.transcript.split_whitespace().count() >= 5);
    }

    #[test]
    fn load_wav_24k_mono_reads_pcm16_directly() {
        let tmp = tempfile::tempdir().unwrap();
        let wav = tmp.path().join("test.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
        writer.write_sample(0i16).unwrap();
        writer.write_sample(16384i16).unwrap();
        writer.write_sample(-16384i16).unwrap();
        writer.finalize().unwrap();

        let samples = load_wav_24k_mono(&wav, Path::new("ffmpeg")).unwrap();
        assert_eq!(samples.len(), 3);
        assert!((samples[1] - 0.5).abs() < 1e-4);
        assert!((samples[2] + 0.5).abs() < 1e-4);
    }
}
