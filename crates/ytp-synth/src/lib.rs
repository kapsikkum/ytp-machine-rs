//! Native pure-Rust Qwen3-TTS voice cloning & synthesis engine (`qwen_tts` + `candle-core`).

pub mod download;
pub mod ref_clip;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use anyhow::{bail, Context, Result};
use candle_core::{DType, Device, Tensor};
use qwen_tts::model::loader::{LoaderConfig, ModelLoader};
use qwen_tts::model::options::VoiceCloneOptions;
use qwen_tts::model::types::SUPPORTED_LANGUAGES;
use qwen_tts::model::voice_clone::VoiceClonePromptItem;
use qwen_tts::model::Model;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ytp_music::sing::{sing_audio, SingOptions, Span};

/// Native output sample rate for Qwen3-TTS-12Hz (24 kHz mono).
pub const SAMPLE_RATE: u32 = 24_000;

/// 20 ms crossfade in samples at 24 kHz.
const CROSSFADE_SAMPLES: usize = 480;

/// Select the compute device based on `YTP_SYNTH_DEVICE` (`auto|cpu|cuda`) and compiled features.
pub fn select_device() -> (Device, &'static str) {
    let pref = std::env::var("YTP_SYNTH_DEVICE")
        .unwrap_or_else(|_| "auto".to_string())
        .trim()
        .to_ascii_lowercase();

    if pref == "cpu" {
        return (Device::Cpu, "cpu");
    }

    #[cfg(feature = "cuda")]
    {
        if pref == "cuda" || pref == "auto" || pref.is_empty() {
            match Device::new_cuda(0) {
                Ok(dev) => {
                    tracing::info!("ytp-synth: using CUDA device 0");
                    return (dev, "cuda");
                }
                Err(e) => {
                    tracing::warn!(error = %e, "ytp-synth: CUDA unavailable, falling back to CPU");
                }
            }
        }
    }

    (Device::Cpu, "cpu")
}

/// Parsed inline markup segment from synth input text.
#[derive(Debug, Clone, PartialEq)]
pub enum Segment {
    Text(String),
    Pause(f64),
    Noise(String),
}

/// Parse `[pause]`, `[pause=0.7]`, `[breath]`, and `*noise*` tags into ordered segments.
pub fn parse_segments(input: &str) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;

    let flush_text = |buf: &mut String, out: &mut Vec<Segment>| {
        let trimmed = buf.trim();
        if !trimmed.is_empty() {
            out.push(Segment::Text(trimmed.to_string()));
        }
        buf.clear();
    };

    while i < bytes.len() {
        let ch = input[i..].chars().next().unwrap();
        if ch == '[' {
            if let Some(rel_end) = input[i + 1..].find(']') {
                let inner = input[i + 1..i + 1 + rel_end].trim();
                let lower = inner.to_ascii_lowercase();
                if lower == "pause" {
                    flush_text(&mut buf, &mut out);
                    out.push(Segment::Pause(0.45));
                    i += rel_end + 2;
                    continue;
                } else if let Some(val) = lower.strip_prefix("pause=") {
                    if let Ok(secs) = val.trim().trim_end_matches('s').parse::<f64>() {
                        if secs.is_finite() && secs > 0.0 {
                            flush_text(&mut buf, &mut out);
                            out.push(Segment::Pause(secs.clamp(0.05, 10.0)));
                            i += rel_end + 2;
                            continue;
                        }
                    }
                } else if lower == "breath" {
                    flush_text(&mut buf, &mut out);
                    out.push(Segment::Noise("breath".to_string()));
                    i += rel_end + 2;
                    continue;
                }
            }
        } else if ch == '*' {
            if let Some(rel_end) = input[i + 1..].find('*') {
                let inner = input[i + 1..i + 1 + rel_end].trim();
                if !inner.is_empty()
                    && inner.len() <= 32
                    && inner
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == ' ')
                {
                    flush_text(&mut buf, &mut out);
                    out.push(Segment::Noise(inner.to_ascii_lowercase()));
                    i += rel_end + 2;
                    continue;
                }
            }
        }

        buf.push(ch);
        i += ch.len_utf8();
    }

    flush_text(&mut buf, &mut out);
    out
}

/// Concatenate audio chunks with linear crossfade (`fade_samples`) between adjacent chunks.
pub fn concat_with_crossfade(chunks: &[Vec<f32>], fade_samples: usize) -> Vec<f32> {
    let mut out: Vec<f32> = Vec::new();
    for chunk in chunks {
        if chunk.is_empty() {
            continue;
        }
        if out.is_empty() || fade_samples == 0 {
            out.extend_from_slice(chunk);
            continue;
        }
        let fade = fade_samples.min(out.len() / 2).min(chunk.len() / 2);
        if fade == 0 {
            out.extend_from_slice(chunk);
            continue;
        }
        let start = out.len() - fade;
        for k in 0..fade {
            let t = (k as f32 + 0.5) / fade as f32;
            out[start + k] = out[start + k] * (1.0 - t) + chunk[k] * t;
        }
        out.extend_from_slice(&chunk[fade..]);
    }
    out
}

/// Optional synthesis parameters accepted from `POST /api/synth/generate`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SynthOptions {
    #[serde(default)]
    pub tone: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub speed: Option<f64>,
    #[serde(default)]
    pub guidance: Option<f64>,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub top_p: Option<f64>,
    #[serde(default)]
    pub top_k: Option<usize>,
    #[serde(default)]
    pub repetition_penalty: Option<f64>,
    #[serde(default)]
    pub max_new_tokens: Option<usize>,
    #[serde(default)]
    pub seed: Option<Value>,
    #[serde(default)]
    pub sing: Option<bool>,
    #[serde(default)]
    pub vocode: Option<bool>,
    #[serde(default)]
    pub sing_key: Option<i32>,
    #[serde(default)]
    pub sing_shape: Option<usize>,
    #[serde(default)]
    pub sing_amount: Option<f64>,
    #[serde(default)]
    pub sing_vibrato: Option<f64>,
    #[serde(default)]
    pub sing_cute: Option<f64>,
}

/// Input request for [`SynthEngine::generate`].
#[derive(Debug, Clone)]
pub struct SynthRequest {
    pub text: String,
    pub corpus_dir: PathBuf,
    pub output_dir: PathBuf,
    pub options: SynthOptions,
}

/// Approximate per-word timing entry in the generated clip.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WordTiming {
    pub word: String,
    pub start: f64,
    pub end: f64,
}

/// Result returned by [`SynthEngine::generate`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SynthResult {
    pub audio_file: String,
    pub mp3_file: Option<String>,
    pub duration: f64,
    pub sample_rate: u32,
    pub seed: u64,
    pub mode: String,
    pub backend: String,
    pub device: String,
    pub words: Vec<WordTiming>,
}

struct LoadedModel {
    model_dir: PathBuf,
    model: Model,
}

/// Native Qwen3-TTS inference engine with cached model and voice-clone prompts.
pub struct SynthEngine {
    data_dir: PathBuf,
    ffmpeg: PathBuf,
    device: Device,
    device_name: &'static str,
    loaded: Mutex<Option<LoadedModel>>,
    prompts: Mutex<HashMap<(PathBuf, String), VoiceClonePromptItem>>,
}

impl SynthEngine {
    pub fn new(data_dir: PathBuf, ffmpeg: PathBuf) -> Self {
        let (device, device_name) = select_device();
        Self {
            data_dir,
            ffmpeg,
            device,
            device_name,
            loaded: Mutex::new(None),
            prompts: Mutex::new(HashMap::new()),
        }
    }

    pub fn device_name(&self) -> &'static str {
        self.device_name
    }

    pub fn is_model_downloaded(&self, corpus_dir: &Path, voice_manifest: Option<&Value>) -> bool {
        let resolved = download::resolve_model_dir(&self.data_dir, corpus_dir, voice_manifest);
        download::is_model_ready(&resolved.dir)
    }

    pub fn clear_prompt_cache(&self) {
        if let Ok(mut g) = self.prompts.lock() {
            g.clear();
        }
    }

    /// Synthesize speech into `<output_dir>/<id>.wav` (and `.mp3` when ffmpeg succeeds).
    pub fn generate(&self, req: &SynthRequest) -> Result<SynthResult> {
        let segments = parse_segments(&req.text);
        if segments.is_empty() {
            bail!("no speakable text or pauses found in input");
        }

        let seed = parse_seed(req.options.seed.as_ref());
        let voice_manifest = load_voice_manifest(&req.corpus_dir);
        let resolved =
            download::resolve_model_dir(&self.data_dir, &req.corpus_dir, voice_manifest.as_ref());
        let model_dir = download::ensure_model_downloaded(&resolved)?;

        let requested_tone = req.options.tone.as_deref().unwrap_or("auto");
        let ref_clip = ref_clip::resolve_ref_clip(
            &req.corpus_dir,
            voice_manifest.as_ref(),
            requested_tone,
            &self.ffmpeg,
        )?;

        let language = normalize_language(
            req.options
                .language
                .as_deref()
                .or_else(|| {
                    voice_manifest
                        .as_ref()
                        .and_then(|v| v.get("language"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("auto"),
        );

        let guidance = req.options.guidance.unwrap_or(3.0);
        let default_temp = (1.15 - 0.08 * guidance).clamp(0.65, 1.05);
        let vc_opts = VoiceCloneOptions {
            do_sample: Some(true),
            temperature: Some(req.options.temperature.unwrap_or(default_temp)),
            top_p: Some(req.options.top_p.unwrap_or(0.95)),
            top_k: Some(req.options.top_k.unwrap_or(50)),
            repetition_penalty: Some(req.options.repetition_penalty.unwrap_or(1.05)),
            max_new_tokens: req.options.max_new_tokens,
            ..VoiceCloneOptions::default()
        };

        // Load/cache model + voice clone prompt, then run synthesis for all text segments.
        let mut chunks: Vec<Vec<f32>> = Vec::with_capacity(segments.len());
        let mut word_timings: Vec<WordTiming> = Vec::new();
        let mut cursor_sec = 0.0f64;

        {
            let mut model_guard = self
                .loaded
                .lock()
                .map_err(|_| anyhow::anyhow!("synth model mutex poisoned"))?;

            let need_reload = model_guard
                .as_ref()
                .is_none_or(|m| m.model_dir != model_dir);
            if need_reload {
                tracing::info!(
                    model_dir = %model_dir.display(),
                    device = self.device_name,
                    "loading Qwen3-TTS model"
                );
                let loader = ModelLoader::from_local_dir(&model_dir)
                    .map_err(|e| anyhow::anyhow!("failed to open Qwen3-TTS model dir: {e}"))?;
                let model = loader
                    .load_tts_model(&self.device, &LoaderConfig::default())
                    .map_err(|e| anyhow::anyhow!("failed to load Qwen3-TTS weights: {e}"))?;
                *model_guard = Some(LoadedModel {
                    model_dir: model_dir.clone(),
                    model,
                });
                self.clear_prompt_cache();
            }

            let loaded = model_guard.as_mut().expect("model just loaded");

            // Retrieve or compute cached VoiceClonePromptItem for (corpus_dir, tone).
            let prompt_key = (req.corpus_dir.clone(), ref_clip.tone.clone());
            let prompt = {
                let cached = self
                    .prompts
                    .lock()
                    .ok()
                    .and_then(|g| g.get(&prompt_key).cloned());
                if let Some(p) = cached {
                    p
                } else {
                    let ref_samples = ref_clip::load_wav_24k_mono(&ref_clip.wav_path, &self.ffmpeg)?;
                    let ref_tensor =
                        Tensor::from_vec(ref_samples.clone(), (ref_samples.len(),), &self.device)?;
                    let x_vector_only = ref_clip.transcript.is_none();
                    let p = loaded.model.create_voice_clone_prompt_with_sample_rate(
                        &ref_tensor,
                        SAMPLE_RATE,
                        ref_clip.transcript.clone(),
                        x_vector_only,
                    )?;
                    if let Ok(mut g) = self.prompts.lock() {
                        g.insert(prompt_key, p.clone());
                    }
                    p
                }
            };

            for (seg_idx, seg) in segments.iter().enumerate() {
                match seg {
                    Segment::Text(text_seg) => {
                        let res = loaded.model.generate_voice_clone_from_text(
                            text_seg,
                            &prompt,
                            &language,
                            Some(vc_opts.clone()),
                        )?;
                        let samples = res
                            .audio
                            .to_dtype(DType::F32)?
                            .flatten_all()?
                            .to_vec1::<f32>()?;
                        let seg_dur = samples.len() as f64 / SAMPLE_RATE as f64;
                        append_estimated_words(&mut word_timings, text_seg, cursor_sec, seg_dur);
                        cursor_sec += seg_dur;
                        chunks.push(samples);
                    }
                    Segment::Pause(secs) => {
                        let n = (*secs * SAMPLE_RATE as f64).round() as usize;
                        cursor_sec += n as f64 / SAMPLE_RATE as f64;
                        chunks.push(vec![0.0f32; n]);
                    }
                    Segment::Noise(label) => {
                        if let Some(noise_samples) = ref_clip::find_noise_clip(
                            &req.corpus_dir,
                            label,
                            seed.wrapping_add(seg_idx as u64),
                            &self.ffmpeg,
                        ) {
                            let dur = noise_samples.len() as f64 / SAMPLE_RATE as f64;
                            cursor_sec += dur;
                            chunks.push(noise_samples);
                        } else if label == "breath" {
                            let n = (0.25 * SAMPLE_RATE as f64) as usize;
                            cursor_sec += n as f64 / SAMPLE_RATE as f64;
                            chunks.push(vec![0.0f32; n]);
                        }
                    }
                }
            }
        }

        let mut samples = concat_with_crossfade(&chunks, CROSSFADE_SAMPLES);
        if samples.is_empty() {
            bail!("synthesis produced 0 audio samples");
        }

        // Apply speed via ffmpeg atempo if != 1.0
        let speed = req.options.speed.unwrap_or(1.0).clamp(0.25, 4.0);
        if (speed - 1.0).abs() > 1e-3 {
            samples = apply_atempo(&samples, speed, &self.ffmpeg)?;
            for w in &mut word_timings {
                w.start /= speed;
                w.end /= speed;
            }
        }

        // Apply optional singing / vocoder via ytp_music::sing::sing_audio
        let do_sing = req.options.sing.unwrap_or(false);
        let do_vocode = req.options.vocode.unwrap_or(false);
        if do_sing || do_vocode {
            let dur = samples.len() as f64 / SAMPLE_RATE as f64;
            let spans: Vec<Span> = if word_timings.is_empty() {
                vec![Span {
                    start: 0.0,
                    end: dur,
                }]
            } else {
                word_timings
                    .iter()
                    .map(|w| Span {
                        start: w.start,
                        end: w.end.min(dur),
                    })
                    .collect()
            };
            let sing_opts = SingOptions {
                sing: do_sing,
                vocode: do_vocode,
                key: req.options.sing_key.unwrap_or(0).rem_euclid(12),
                shape: req.options.sing_shape.unwrap_or(0).min(4),
                amount: req.options.sing_amount.unwrap_or(1.0).clamp(0.0, 1.0),
                vibrato: req.options.sing_vibrato.unwrap_or(0.0).clamp(0.0, 2.0),
                cute: req.options.sing_cute.unwrap_or(0.0).clamp(0.0, 1.0),
                melody: None,
            };
            let marks = vec![None; spans.len()];
            let vocoded = vec![do_vocode; spans.len()];
            samples = sing_audio(&samples, SAMPLE_RATE, &spans, &sing_opts, &marks, seed, &vocoded);
        }

        std::fs::create_dir_all(&req.output_dir)?;
        let id = format!("synth_{:016x}", rand::thread_rng().gen::<u64>());
        let wav_name = format!("{id}.wav");
        let wav_path = req.output_dir.join(&wav_name);
        write_wav_24k_mono(&wav_path, &samples)?;

        let mp3_name = format!("{id}.mp3");
        let mp3_path = req.output_dir.join(&mp3_name);
        let mp3_file = if encode_mp3(&wav_path, &mp3_path, &self.ffmpeg) {
            Some(mp3_name)
        } else {
            None
        };

        let duration = samples.len() as f64 / SAMPLE_RATE as f64;
        let mode = if resolved.is_finetuned {
            "fine-tuned"
        } else {
            "zero-shot"
        };

        Ok(SynthResult {
            audio_file: wav_name,
            mp3_file,
            duration,
            sample_rate: SAMPLE_RATE,
            seed,
            mode: mode.to_string(),
            backend: "qwen3-tts-rs".to_string(),
            device: self.device_name.to_string(),
            words: word_timings,
        })
    }
}

fn load_voice_manifest(corpus_dir: &Path) -> Option<Value> {
    let path = corpus_dir.join("voice").join("voice.json");
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(|v| v.is_object())
}

fn normalize_language(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if SUPPORTED_LANGUAGES.contains(&lower.as_str()) {
        lower
    } else {
        "auto".to_string()
    }
}

fn parse_seed(raw: Option<&Value>) -> u64 {
    if let Some(v) = raw {
        if let Some(n) = v.as_u64() {
            return n;
        }
        if let Some(n) = v.as_i64() {
            return n.unsigned_abs();
        }
        if let Some(s) = v.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                if let Ok(n) = trimmed.parse::<u64>() {
                    return n;
                }
                let mut h: u64 = 0xcbf29ce484222325;
                for b in trimmed.as_bytes() {
                    h ^= *b as u64;
                    h = h.wrapping_mul(0x100000001b3);
                }
                return h;
            }
        }
    }
    rand::thread_rng().gen::<u32>() as u64
}

fn append_estimated_words(out: &mut Vec<WordTiming>, text: &str, start_sec: f64, dur_sec: f64) {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() || dur_sec <= 0.0 {
        return;
    }
    let total_weight: f64 = words
        .iter()
        .map(|w| w.chars().count().max(1) as f64)
        .sum();
    let mut t = start_sec;
    for w in words {
        let frac = w.chars().count().max(1) as f64 / total_weight;
        let w_dur = dur_sec * frac;
        out.push(WordTiming {
            word: w.to_string(),
            start: t,
            end: t + w_dur,
        });
        t += w_dur;
    }
}

fn write_wav_24k_mono(path: &Path, samples: &[f32]) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)
        .with_context(|| format!("failed to create wav {}", path.display()))?;
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        let i = (clamped * 32767.0).round() as i16;
        writer.write_sample(i)?;
    }
    writer.finalize()?;
    Ok(())
}

fn encode_mp3(wav_path: &Path, mp3_path: &Path, ffmpeg: &Path) -> bool {
    Command::new(ffmpeg)
        .args(["-y", "-v", "error", "-i"])
        .arg(wav_path)
        .args(["-c:a", "libmp3lame", "-b:a", "192k"])
        .arg(mp3_path)
        .status()
        .is_ok_and(|s| s.success() && mp3_path.is_file())
}

fn build_atempo_chain(speed: f64) -> String {
    let mut rem = speed.clamp(0.25, 4.0);
    let mut filters = Vec::new();
    while rem > 2.0 {
        filters.push("atempo=2.0".to_string());
        rem /= 2.0;
    }
    while rem < 0.5 {
        filters.push("atempo=0.5".to_string());
        rem /= 0.5;
    }
    filters.push(format!("atempo={rem:.4}"));
    filters.join(",")
}

fn apply_atempo(samples: &[f32], speed: f64, ffmpeg: &Path) -> Result<Vec<f32>> {
    use std::io::Write;
    use std::process::Stdio;

    let filter = build_atempo_chain(speed);
    let mut child = Command::new(ffmpeg)
        .args([
            "-v",
            "error",
            "-f",
            "f32le",
            "-ar",
            &SAMPLE_RATE.to_string(),
            "-ac",
            "1",
            "-i",
            "pipe:0",
            "-filter:a",
            &filter,
            "-f",
            "f32le",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to spawn ffmpeg for atempo ({})", ffmpeg.display()))?;

    if let Some(mut stdin) = child.stdin.take() {
        let mut raw = Vec::with_capacity(samples.len() * 4);
        for &s in samples {
            raw.extend_from_slice(&s.to_le_bytes());
        }
        let _ = stdin.write_all(&raw);
    }

    let output = child.wait_with_output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("ffmpeg atempo failed: {}", stderr.trim());
    }

    let mut out = Vec::with_capacity(output.stdout.len() / 4);
    for chunk in output.stdout.chunks_exact(4) {
        out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_segments_handles_pauses_breath_and_noises() {
        let segs = parse_segments("Hello [pause] world [pause=0.7] [breath] *click* bye!");
        assert_eq!(
            segs,
            vec![
                Segment::Text("Hello".into()),
                Segment::Pause(0.45),
                Segment::Text("world".into()),
                Segment::Pause(0.7),
                Segment::Noise("breath".into()),
                Segment::Noise("click".into()),
                Segment::Text("bye!".into()),
            ]
        );
    }

    #[test]
    fn concat_with_crossfade_blends_overlap() {
        let a = vec![1.0f32; 10];
        let b = vec![0.0f32; 10];
        let out = concat_with_crossfade(&[a, b], 4);
        // 10 + 10 - 4 = 16 samples
        assert_eq!(out.len(), 16);
        assert!((out[0] - 1.0).abs() < 1e-6);
        assert!(out[6] < 1.0 && out[6] > 0.0);
        assert!(out[9] < out[6]);
        assert!((out[15] - 0.0).abs() < 1e-6);
    }

    #[test]
    fn build_atempo_chain_handles_extremes() {
        assert_eq!(build_atempo_chain(1.5), "atempo=1.5000");
        assert_eq!(build_atempo_chain(3.0), "atempo=2.0,atempo=1.5000");
        assert_eq!(build_atempo_chain(0.25), "atempo=0.5,atempo=0.5000");
    }

    #[test]
    fn normalize_language_accepts_supported_and_falls_back() {
        assert_eq!(normalize_language("English"), "english");
        assert_eq!(normalize_language("AUTO"), "auto");
        assert_eq!(normalize_language("klingon"), "auto");
    }

    #[test]
    fn select_device_defaults_to_cpu_without_cuda_feature() {
        let (_dev, name) = select_device();
        #[cfg(not(feature = "cuda"))]
        assert_eq!(name, "cpu");
        #[cfg(feature = "cuda")]
        assert!(name == "cuda" || name == "cpu");
    }
}
