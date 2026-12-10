//! CLI subcommands for `ytp-machine`: `corpus`, `ytpmv`, `midi`, and `bot`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use serde_json::{json, Value};
use ytp_corpus::{bundle, slug_from_filename, CorpusStore, Limits};
use ytp_media::FfmpegRenderer;
use ytp_music::music::{Note, Song};
use ytp_splice::Pool;
use ytp_ytpmv::mix::{self, Request};
use ytp_ytpmv::recommend::{recommend, AnalysisStore};
use ytp_ytpmv::samples::{Bank, Banks, Env};
use ytp_ytpmv::settings::{default_settings_for, Options};

#[derive(Subcommand)]
pub enum CorpusCmd {
    /// Pack a corpus directory into a `.tar.zst` bundle.
    Pack {
        corpus_dir: PathBuf,
        out: PathBuf,
    },
    /// Unpack a `.tar.zst` bundle into a destination directory.
    Unpack {
        bundle: PathBuf,
        dest: PathBuf,
    },
    /// Install a `.tar.zst` bundle into `<data-dir>/corpora`.
    Install {
        bundle: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        replace: bool,
    },
    /// Verify and migrate an installed corpus database.
    Migrate {
        name: String,
    },
    /// Pack an existing corpus directory and install it into `<data-dir>/corpora`.
    SeedDirectory {
        src_dir: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        replace: bool,
    },
    /// List installed corpora.
    List,
    /// Show detailed stats and diagnostics for a corpus.
    Info {
        name: String,
    },
    /// Measure clip tone features and assign tone categories.
    MeasureTone {
        name: String,
        #[arg(long)]
        source_id: Option<i64>,
        #[arg(long)]
        redo: bool,
    },
    /// Detect non-speech noises in gaps between clips.
    FindNoises {
        name: String,
        #[arg(long)]
        source_id: Option<i64>,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        label: Option<String>,
        #[arg(long, default_value_t = 0.12)]
        min_dur: f64,
    },
    /// Re-transcode corpus source videos to clean H.264/AAC faststart MP4.
    Retranscode {
        name: String,
        #[arg(long, env = "YTP_FFMPEG")]
        ffmpeg: Option<PathBuf>,
        #[arg(long, default_value_t = 20)]
        crf: u8,
    },
}

#[derive(clap::Args)]
pub struct YtpmvArgs {
    /// Path to the MIDI file.
    pub midi: PathBuf,
    /// Corpus / voice name to use (first installed when omitted).
    #[arg(long, alias = "voice")]
    pub corpus: Option<String>,
    /// Output file path (`.mp4` or `.wav` with `--audio-only`).
    #[arg(short, long)]
    pub out: Option<PathBuf>,
    /// Render audio-only WAV instead of MP4 video.
    #[arg(long)]
    pub audio_only: bool,
    /// Describe the song and parts, then exit.
    #[arg(long, alias = "list-parts")]
    pub info: bool,
    /// Synthesise with chiptune synth instead of speech samples.
    #[arg(long)]
    pub synth: bool,
    /// Chiptune chip preset (e.g. md, md-voice, nes, nes-voice, sms, snes, gb, gbc, opl2, opl3, sid, sid8580).
    #[arg(long, num_args = 0..=1, default_missing_value = "md")]
    pub chip: Option<String>,
    /// Only as many notes at once as the chip had channels for.
    #[arg(long)]
    pub accurate: bool,
    /// Start offset in seconds.
    #[arg(long, default_value_t = 0.0)]
    pub start: f64,
    /// Maximum length in seconds.
    #[arg(long, alias = "seconds")]
    pub max: Option<f64>,
    /// Tempo / speed multiplier (e.g. 1.0).
    #[arg(long, alias = "tempo")]
    pub speed: Option<f64>,
    /// Global pitch transpose in semitones.
    #[arg(long)]
    pub transpose: Option<i32>,
    /// Write each part's word on its tile.
    #[arg(long)]
    pub labels: bool,
    /// Take variation mode: off, rotate, random, or ultra.
    #[arg(long)]
    pub vary: Option<String>,
    /// Slight per-hit level and drum tuning jitter.
    #[arg(long, overrides_with = "no_jitter")]
    pub jitter: bool,
    /// Disable per-hit jitter.
    #[arg(long, overrides_with = "jitter")]
    pub no_jitter: bool,
    /// Measure every part and balance levels by role (on by default).
    #[arg(long, overrides_with = "no_balance")]
    pub balance: bool,
    /// Disable automatic loudness balancing (use fixed role levels).
    #[arg(long, overrides_with = "balance")]
    pub no_balance: bool,
    /// Play only these parts (repeatable; matches part id, role, or name substring).
    #[arg(long)]
    pub only: Vec<String>,
    /// Per-part word/phrase override (`PART=WORDS`), or bare part id to solo.
    #[arg(long, value_name = "PART=WORDS")]
    pub part: Vec<String>,
    /// Per-part take index override (`PART=TAKE`).
    #[arg(long, value_name = "PART=TAKE")]
    pub take: Vec<String>,
    /// Per-part octave shift override (`PART=OCTAVE`).
    #[arg(long, value_name = "PART=OCTAVE")]
    pub octave: Vec<String>,
    /// Per-part pitch mode override (`PART=MODE`: perfect, tape, raw).
    #[arg(long, value_name = "PART=MODE")]
    pub mode: Vec<String>,
    /// Per-part volume override (`PART=VOLUME`).
    #[arg(long, value_name = "PART=VOLUME")]
    pub volume: Vec<String>,
    /// Per-part stereo pan override (`PART=PAN`, -1..1).
    #[arg(long, value_name = "PART=PAN")]
    pub pan: Vec<String>,
    /// Per-part sustain mode override (`PART=SUSTAIN`: note, ring, cut).
    #[arg(long, value_name = "PART=SUSTAIN")]
    pub sustain: Vec<String>,
    /// Per-part tone / chip voice override (`PART=TONE`).
    #[arg(long, value_name = "PART=TONE")]
    pub tone: Vec<String>,
    /// Measure finished audio note-by-note tuning in cents (single pitched part).
    #[arg(long)]
    pub check: bool,
    /// Maximum video height (e.g. 720, 1080).
    #[arg(long, default_value_t = 720)]
    pub max_height: u32,
    /// Video tile layout mode.
    #[arg(long)]
    pub layout: Option<String>,
    /// ffmpeg binary path.
    #[arg(long, env = "YTP_FFMPEG")]
    pub ffmpeg: Option<PathBuf>,
}

#[derive(Subcommand)]
pub enum MidiCmd {
    /// Convert a MIDI file into a 4-channel NES 2A03 friendly arrangement (2 Pulse, 1 Triangle, 1 Noise).
    MakeNesFriendly {
        midi: PathBuf,
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Global transpose in semitones before clamping.
        #[arg(long, default_value_t = 0)]
        transpose: i32,
    },
}

#[derive(Subcommand)]
pub enum BotCmd {
    /// Validate Matrix and Discord bot environment configuration.
    CheckConfig,
}

pub async fn run_corpus(data_dir: PathBuf, cmd: CorpusCmd) -> Result<()> {
    match cmd {
        CorpusCmd::Pack { corpus_dir, out } => {
            bundle::pack_corpus(&corpus_dir, &out).context("packing corpus")?;
            println!("packed {} -> {}", corpus_dir.display(), out.display());
        }
        CorpusCmd::Unpack { bundle, dest } => {
            std::fs::create_dir_all(&dest)?;
            bundle::extract(&bundle, &dest, Limits::default()).context("unpacking corpus")?;
            println!("unpacked {} -> {}", bundle.display(), dest.display());
        }
        CorpusCmd::Install {
            bundle,
            name,
            replace,
        } => {
            let store = CorpusStore::open(data_dir.join("corpora"), Limits::default())?;
            let slug = name.unwrap_or_else(|| {
                slug_from_filename(
                    bundle
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("corpus"),
                )
            });
            let c = store.install(&bundle, &slug, replace).await?;
            println!(
                "installed {} ({} words, {} clips, {} sources)",
                c.name, c.words, c.clips, c.sources
            );
        }
        CorpusCmd::Migrate { name } => {
            let store = CorpusStore::open(data_dir.join("corpora"), Limits::default())?;
            let c = store.get(&name).await?;
            let diag = store.diagnostics(&name).await?;
            println!(
                "corpus {}: {} words, {} clips, {} sources, schema v{}",
                c.name, c.words, c.clips, c.sources, diag.schema_version
            );
        }
        CorpusCmd::SeedDirectory {
            src_dir,
            name,
            replace,
        } => {
            let store = CorpusStore::open(data_dir.join("corpora"), Limits::default())?;
            let slug = name.unwrap_or_else(|| {
                slug_from_filename(
                    src_dir
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("corpus"),
                )
            });
            let tmp = store.upload_path();
            bundle::pack_corpus(&src_dir, &tmp).context("packing source directory")?;
            let res = store.install(&tmp, &slug, replace).await;
            let _ = std::fs::remove_file(&tmp);
            let c = res?;
            println!(
                "seeded {} ({} words, {} clips, {} sources)",
                c.name, c.words, c.clips, c.sources
            );
        }
        CorpusCmd::List => {
            let store = CorpusStore::open(data_dir.join("corpora"), Limits::default())?;
            let list = store.list().await?;
            if list.is_empty() {
                println!("no corpora installed in {}", store.root().display());
            } else {
                for c in list {
                    println!(
                        "{}\t{} words\t{} clips\t{} sources\t{:.1} MB",
                        c.name,
                        c.words,
                        c.clips,
                        c.sources,
                        c.size_bytes as f64 / (1024.0 * 1024.0)
                    );
                }
            }
        }
        CorpusCmd::Info { name } => {
            let store = CorpusStore::open(data_dir.join("corpora"), Limits::default())?;
            let c = store.get(&name).await?;
            let diag = store.diagnostics(&name).await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "corpus": c,
                    "diagnostics": diag,
                }))?
            );
        }
        CorpusCmd::MeasureTone {
            name,
            source_id,
            redo,
        } => {
            let store = CorpusStore::open(data_dir.join("corpora"), Limits::default())?;
            let rep = store.measure_tone(&name, source_id, redo).await?;
            println!("{}", serde_json::to_string_pretty(&rep)?);
        }
        CorpusCmd::FindNoises {
            name,
            source_id,
            apply,
            label,
            min_dur,
        } => {
            let store = CorpusStore::open(data_dir.join("corpora"), Limits::default())?;
            let rep = store
                .find_noises(&name, source_id, apply, label.as_deref(), min_dur)
                .await?;
            println!("{}", serde_json::to_string_pretty(&rep)?);
        }
        CorpusCmd::Retranscode { name, ffmpeg, crf } => {
            let store = CorpusStore::open(data_dir.join("corpora"), Limits::default())?;
            let sources = store.sources(&name).await?;
            let ffmpeg = ffmpeg.unwrap_or_else(|| PathBuf::from("ffmpeg"));
            let mut ok = 0usize;
            for src in sources {
                let path = store.source_file(&name, src.id).await?;
                if !path.is_file() {
                    continue;
                }
                let tmp = path.with_extension("retranscode.tmp.mp4");
                let status = std::process::Command::new(&ffmpeg)
                    .args([
                        "-y",
                        "-v",
                        "error",
                        "-nostdin",
                        "-i",
                    ])
                    .arg(&path)
                    .args([
                        "-c:v",
                        "libx264",
                        "-preset",
                        "medium",
                        "-crf",
                        &crf.to_string(),
                        "-pix_fmt",
                        "yuv420p",
                        "-c:a",
                        "aac",
                        "-b:a",
                        "192k",
                        "-movflags",
                        "+faststart",
                    ])
                    .arg(&tmp)
                    .status()
                    .with_context(|| format!("running ffmpeg on {}", path.display()))?;
                if !status.success() {
                    let _ = std::fs::remove_file(&tmp);
                    bail!("ffmpeg failed on {}", path.display());
                }
                std::fs::rename(&tmp, &path)?;
                ok += 1;
                println!("retranscoded {}", path.display());
            }
            println!("retranscoded {ok} source file(s) in {name}");
        }
    }
    Ok(())
}

fn find_part_id(song: &Song, name: &str) -> Result<String> {
    let needle = name.to_lowercase();
    if let Some(p) = song.parts.iter().find(|p| p.id.to_lowercase() == needle) {
        return Ok(p.id.clone());
    }
    if let Some(p) = song.parts.iter().find(|p| {
        p.role.to_lowercase() == needle
            || p.role
                .rsplit(':')
                .next()
                .is_some_and(|tail| tail.to_lowercase() == needle)
    }) {
        return Ok(p.id.clone());
    }
    if let Some(p) = song.parts.iter().find(|p| p.name.to_lowercase().contains(&needle)) {
        return Ok(p.id.clone());
    }
    let avail: Vec<String> = song.parts.iter().map(|p| format!("{} ({})", p.id, p.name)).collect();
    bail!("no part called {name:?}; parts are: {}", avail.join(", "));
}

fn apply_kv(
    song: &Song,
    overrides: &mut BTreeMap<String, serde_json::Map<String, Value>>,
    spec: &str,
    key: &str,
    parse_val: impl FnOnce(&str) -> Result<Value>,
) -> Result<()> {
    let Some((name, raw)) = spec.split_once('=') else {
        bail!("expected PART=VALUE, got {spec:?}");
    };
    let pid = find_part_id(song, name)?;
    let val = parse_val(raw)?;
    overrides.entry(pid).or_default().insert(key.to_string(), val);
    Ok(())
}

fn check_tuning(song: &Song, prep: &mix::Prepared, mixed: &mix::Mixed) {
    let heard: Vec<&str> = prep
        .playing
        .iter()
        .filter(|id| {
            prep.settings
                .get(*id)
                .is_some_and(|s| !s.mute && s.text.as_deref().is_some_and(|t| !t.is_empty()))
        })
        .map(String::as_str)
        .collect();
    if heard.len() != 1 {
        println!("--check needs exactly one audible part (use --only)");
        return;
    }
    let pid = heard[0];
    let Some(part) = song.part(pid) else { return };
    if part.is_drums() {
        println!("--check measures pitched parts; drums have no note to be on");
        return;
    }
    let Some(s) = prep.settings.get(pid) else { return };
    let mono: Vec<f32> = mixed
        .stereo
        .as_chunks::<2>()
        .0
        .iter()
        .map(|lr| 0.5 * (lr[0] + lr[1]))
        .collect();
    let sr = ytp_ytpmv::SR;
    let speed = prep.opts.speed;
    let mut notes: Vec<&Note> = part.notes.iter().collect();
    notes.sort_by(|a, b| a.start.total_cmp(&b.start));

    let mut errs: Vec<f64> = Vec::new();
    for (i, n) in notes.iter().enumerate() {
        let a = n.start / speed;
        let b = (n.start + n.dur) / speed;
        if b - a < 0.06 || (b * sr as f64) as usize > mono.len() {
            continue;
        }
        let lo = i.saturating_sub(8);
        let hi = (i + 8).min(notes.len());
        let overlaps = notes[lo..hi].iter().enumerate().any(|(off, o)| {
            lo + off != i && o.start < n.start + n.dur && n.start < o.start + o.dur
        });
        if overlaps {
            continue;
        }
        let sa = ((a + 0.01) * sr as f64).max(0.0) as usize;
        let sb = ((b - 0.005) * sr as f64).min(mono.len() as f64) as usize;
        if sb <= sa {
            continue;
        }
        let tr = ytp_music::pitch::track_f0(&mono[sa..sb], sr, 60.0, 600.0, ytp_music::pitch::APERIODIC);
        let mut f: Vec<f64> = tr
            .f0
            .iter()
            .zip(tr.voiced.iter())
            .filter_map(|(&hz, &v)| (v && hz > 0.0).then_some(hz))
            .collect();
        if f.len() < 3 {
            continue;
        }
        let want = ytp_music::pitch::midi_to_hz(
            (n.pitch as i32 + 12 * s.octave + s.transpose + prep.opts.g_transpose) as f64,
        );
        for hz in &mut f {
            *hz = 1200.0 * (*hz / want).log2();
        }
        f.sort_by(|x, y| x.total_cmp(y));
        errs.push(f[f.len() / 2]);
    }
    if errs.is_empty() {
        println!("no voiced notes long enough to measure");
        return;
    }
    let mut octave_slips = 0usize;
    let mut tuned: Vec<f64> = Vec::new();
    for e in errs.iter().map(|v| v.abs()) {
        if (e - 1200.0).abs() < 60.0 {
            octave_slips += 1;
        } else {
            tuned.push(e);
        }
    }
    if tuned.is_empty() {
        println!(
            "tuning over {} solo notes: all {} measured an octave out (tracker, not tuning)",
            errs.len(),
            octave_slips
        );
        return;
    }
    tuned.sort_by(|x, y| x.total_cmp(y));
    let med = tuned[tuned.len() / 2];
    let p90 = tuned[((tuned.len() - 1) as f64 * 0.9).round() as usize];
    if octave_slips > 0 {
        println!(
            "tuning over {} solo notes: median {med:.1} cents off, 90% within {p90:.1} cents, {octave_slips} measured an octave out (tracker, not tuning)",
            errs.len()
        );
    } else {
        println!(
            "tuning over {} solo notes: median {med:.1} cents off, 90% within {p90:.1} cents",
            errs.len()
        );
    }
}

pub async fn run_ytpmv(data_dir: PathBuf, a: YtpmvArgs) -> Result<()> {
    let bytes = std::fs::read(&a.midi)
        .with_context(|| format!("reading MIDI {}", a.midi.display()))?;
    let title = a
        .midi
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("song");
    let song = ytp_music::music::parse(&bytes, title)
        .map_err(|e| anyhow::anyhow!("invalid MIDI: {e}"))?;

    if a.info {
        println!("{}", song.describe());
        println!(
            "key {} (confidence {:.2}), {:.1} BPM, {}/{}",
            song.key, song.key_confidence, song.bpm, song.time_signature.0, song.time_signature.1
        );
        for p in &song.parts {
            let sum = p.summary();
            let rng = sum
                .range
                .as_ref()
                .map(|(lo, hi)| format!("{lo}-{hi}"))
                .unwrap_or_else(|| "kit".to_string());
            println!(
                "  {:14} {:30} {:5} notes  {:8}  role={}",
                p.id, p.name, p.notes.len(), rng, sum.role
            );
        }
        return Ok(());
    }

    let store_corpora = CorpusStore::open(data_dir.join("corpora"), Limits::default())?;
    let corpus_name = match a.corpus {
        Some(c) => {
            let _ = store_corpora.get(&c).await?;
            c
        }
        None if a.synth => String::new(),
        None => store_corpora
            .list()
            .await?
            .into_iter()
            .next()
            .map(|c| c.name)
            .ok_or_else(|| anyhow::anyhow!("no corpus installed; pass --synth or install a corpus"))?,
    };

    let ffmpeg = a.ffmpeg.unwrap_or_else(|| PathBuf::from("ffmpeg"));
    let samples_dir = data_dir.join("cache").join("ytpmv-samples");
    let _ = std::fs::create_dir_all(&samples_dir);
    let renderer = FfmpegRenderer::new(ffmpeg.clone());
    let encoder = ytp_encode::Encoder::new(ffmpeg.clone());
    let env = Env {
        ffmpeg: &ffmpeg,
        renderer: &renderer,
        samples_dir: &samples_dir,
    };

    let mut banks = Banks::new();
    let rec_store = AnalysisStore::new(data_dir.join("cache").join("ytpmv-rec"));
    let mut part_map: BTreeMap<String, serde_json::Map<String, Value>> = BTreeMap::new();
    if !corpus_name.is_empty() {
        let data = store_corpora.load(&corpus_name).await?;
        let pool = Arc::new(Pool::build(&data));
        let bank = Arc::new(Bank::new(&corpus_name, pool));
        let recs = recommend(&song, &bank, &env, &rec_store, &|_, _, _| true)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let rec_map: BTreeMap<String, _> = recs.into_iter().collect();
        for p in &song.parts {
            if let Some(rec) = rec_map.get(&p.id) {
                if let Value::Object(obj) = default_settings_for(p, rec, &corpus_name).to_json() {
                    part_map.insert(p.id.clone(), obj);
                }
            }
        }
        banks.insert(corpus_name.clone(), bank);
    }

    let mut only_list = a.only;
    for spec in &a.part {
        if spec.contains('=') {
            apply_kv(&song, &mut part_map, spec, "text", |v| Ok(json!(v)))?;
        } else {
            only_list.push(spec.clone());
        }
    }
    for spec in &a.take {
        apply_kv(&song, &mut part_map, spec, "take", |v| {
            Ok(json!(v.parse::<i64>().with_context(|| format!("invalid take {v:?}"))?))
        })?;
    }
    for spec in &a.octave {
        apply_kv(&song, &mut part_map, spec, "octave", |v| {
            Ok(json!(v.parse::<i64>().with_context(|| format!("invalid octave {v:?}"))?))
        })?;
    }
    for spec in &a.mode {
        apply_kv(&song, &mut part_map, spec, "mode", |v| Ok(json!(v)))?;
    }
    for spec in &a.volume {
        apply_kv(&song, &mut part_map, spec, "volume", |v| {
            Ok(json!(v.parse::<f64>().with_context(|| format!("invalid volume {v:?}"))?))
        })?;
    }
    for spec in &a.pan {
        apply_kv(&song, &mut part_map, spec, "pan", |v| {
            Ok(json!(v.parse::<f64>().with_context(|| format!("invalid pan {v:?}"))?))
        })?;
    }
    for spec in &a.sustain {
        apply_kv(&song, &mut part_map, spec, "sustain", |v| Ok(json!(v)))?;
    }
    for spec in &a.tone {
        apply_kv(&song, &mut part_map, spec, "tone", |v| Ok(json!(v)))?;
    }

    if !only_list.is_empty() {
        let mut keep = std::collections::HashSet::new();
        for name in &only_list {
            keep.insert(find_part_id(&song, name)?);
        }
        for p in &song.parts {
            if !keep.contains(&p.id) {
                let entry = part_map.entry(p.id.clone()).or_default();
                entry.insert("mute".into(), json!(true));
                entry.insert("visible".into(), json!(false));
            }
        }
    }

    let part_settings: Vec<Value> = part_map
        .into_iter()
        .map(|(id, mut obj)| {
            obj.insert("id".into(), json!(id));
            Value::Object(obj)
        })
        .collect();

    let mut opt_json = json!({
        "synth": a.synth,
        "labels": a.labels,
        "accurate": a.accurate,
    });
    if let Some(chip) = &a.chip {
        opt_json["chip"] = json!(chip);
    }
    if let Some(sp) = a.speed {
        opt_json["speed"] = json!(sp);
    }
    if let Some(tr) = a.transpose {
        opt_json["transpose"] = json!(tr);
    }
    if let Some(vary) = &a.vary {
        opt_json["vary"] = json!(vary);
    }
    if a.jitter {
        opt_json["jitter"] = json!(true);
    } else if a.no_jitter {
        opt_json["jitter"] = json!(false);
    }
    if a.balance {
        opt_json["balance"] = json!(true);
    } else if a.no_balance {
        opt_json["balance"] = json!(false);
    }
    if let Some(layout) = &a.layout {
        opt_json["layout"] = json!(layout);
    }
    let max_secs = a.max.unwrap_or(ytp_ytpmv::MAX_SECONDS);
    let options = Options::from_json(&opt_json, max_secs);
    let out_size = ytp_ytpmv::fit_out_size(a.max_height);

    let req = Request {
        song: &song,
        parts: &part_settings,
        options,
        default_corpus: &corpus_name,
        banks: &banks,
        env: &env,
        store: &rec_store,
        audition: None,
        audio_only: a.audio_only,
        start_seconds: a.start.max(0.0),
        only_part: None,
        out_size,
    };

    let prep = mix::prepare(&req, &|_, _, _| true).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mixed = mix::mix(&prep, &|_, _, _| true).map_err(|e| anyhow::anyhow!("{e}"))?;

    let out_path = a.out.unwrap_or_else(|| {
        let ext = if a.audio_only { "wav" } else { "mp4" };
        a.midi.with_extension(ext)
    });
    if a.audio_only {
        std::fs::write(&out_path, mixed.wav())?;
        println!("wrote WAV {}", out_path.display());
    } else {
        ytp_ytpmv::video::render_video(
            &prep,
            &mixed,
            &env,
            None,
            Some(&encoder),
            &out_path,
            &|_, _, _| true,
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        println!("wrote MP4 {}", out_path.display());
    }
    if a.check {
        check_tuning(&song, &prep, &mixed);
    }
    Ok(())
}

pub fn run_midi(cmd: MidiCmd) -> Result<()> {
    match cmd {
        MidiCmd::MakeNesFriendly {
            midi,
            out,
            transpose,
        } => {
            let bytes = std::fs::read(&midi)
                .with_context(|| format!("reading MIDI {}", midi.display()))?;
            let title = midi
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("song");
            let song = ytp_music::music::parse(&bytes, title)
                .map_err(|e| anyhow::anyhow!("invalid MIDI: {e}"))?;
            let smf = build_nes_friendly_smf(&song, transpose);
            let out_path = out.unwrap_or_else(|| {
                let stem = midi
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("output");
                midi.with_file_name(format!("{stem}_nes.mid"))
            });
            std::fs::write(&out_path, smf)?;
            println!("wrote NES-friendly MIDI {}", out_path.display());
        }
    }
    Ok(())
}

/// Arrange a parsed `Song` into 4 monophonic NES 2A03 tracks (Pulse 1, Pulse 2,
/// Triangle bass, Noise drums) and encode as Standard MIDI File Format 1.
fn build_nes_friendly_smf(song: &Song, transpose: i32) -> Vec<u8> {
    const PPQN: u16 = 480;
    const BPM_US: u32 = 500_000; // 120 BPM => 1 second == 960 ticks

    let mut pulse1: Vec<Note> = Vec::new();
    let mut pulse2: Vec<Note> = Vec::new();
    let mut triangle: Vec<Note> = Vec::new();
    let mut noise: Vec<Note> = Vec::new();

    // Score pitched parts to pick bass (lowest median) and top 2 melodic parts.
    let mut pitched: Vec<(f64, usize, usize)> = Vec::new();
    for (idx, part) in song.parts.iter().enumerate() {
        if part.notes.is_empty() {
            continue;
        }
        if part.is_drums() {
            noise.extend(part.notes.iter().cloned());
        } else {
            pitched.push((part.median_pitch(), part.notes.len(), idx));
        }
    }

    if !pitched.is_empty() {
        // Lowest median pitch part goes to Triangle bass if there are >= 2 pitched parts.
        let bass_pos = if pitched.len() >= 2 {
            pitched
                .iter()
                .enumerate()
                .min_by(|a, b| a.1 .0.total_cmp(&b.1 .0))
                .map(|(i, _)| i)
        } else {
            None
        };
        if let Some(bp) = bass_pos {
            let (_, _, idx) = pitched.remove(bp);
            triangle.extend(song.parts[idx].notes.iter().cloned());
        }
        // Remaining pitched parts sorted by note count desc -> Pulse 1, Pulse 2.
        pitched.sort_by_key(|a| std::cmp::Reverse(a.1));
        if let Some((_, _, idx)) = pitched.first() {
            pulse1.extend(song.parts[*idx].notes.iter().cloned());
        }
        if let Some((_, _, idx)) = pitched.get(1) {
            pulse2.extend(song.parts[*idx].notes.iter().cloned());
        }
    }

    let clamp_fold = |pitch: u8, lo: i32, hi: i32| -> u8 {
        let mut p = pitch as i32 + transpose;
        while p < lo {
            p += 12;
        }
        while p > hi {
            p -= 12;
        }
        p.clamp(0, 127) as u8
    };

    let monophonize = |mut notes: Vec<Note>, lo: i32, hi: i32, keep_high: bool| -> Vec<(u32, u32, u8, u8)> {
        notes.sort_by(|a, b| {
            a.start
                .total_cmp(&b.start)
                .then_with(|| if keep_high { b.pitch.cmp(&a.pitch) } else { a.pitch.cmp(&b.pitch) })
        });
        let mut out: Vec<(u32, u32, u8, u8)> = Vec::new();
        for n in notes {
            let s_tick = (n.start.max(0.0) * 960.0).round() as u32;
            let e_tick = ((n.start + n.dur.max(0.02)) * 960.0).round() as u32;
            let p = clamp_fold(n.pitch, lo, hi);
            let vel = n.velocity.clamp(1, 127);
            if let Some(last) = out.last_mut() {
                if s_tick <= last.0 + 4 {
                    continue; // simultaneous chord note -> drop lower/higher priority
                }
                if last.1 > s_tick {
                    last.1 = s_tick;
                }
            }
            if e_tick > s_tick {
                out.push((s_tick, e_tick, p, vel));
            }
        }
        out
    };

    let t_p1 = monophonize(pulse1, 45, 96, true);
    let t_p2 = monophonize(pulse2, 45, 96, true);
    let t_tri = monophonize(triangle, 33, 72, false);
    let t_noi: Vec<(u32, u32, u8, u8)> = {
        noise.sort_by(|a, b| a.start.total_cmp(&b.start));
        noise
            .into_iter()
            .map(|n| {
                let s = (n.start.max(0.0) * 960.0).round() as u32;
                let e = ((n.start + n.dur.max(0.03)) * 960.0).round() as u32;
                let vel = n.velocity.clamp(1, 127);
                (s, e.max(s + 1), n.pitch.min(127), vel)
            })
            .collect()
    };

    let tracks = vec![
        encode_tempo_track(BPM_US),
        encode_note_track("NES Pulse 1", 0, 80, &t_p1),
        encode_note_track("NES Pulse 2", 1, 80, &t_p2),
        encode_note_track("NES Triangle", 2, 38, &t_tri),
        encode_note_track("NES Noise", 9, 0, &t_noi),
    ];

    let mut smf = Vec::new();
    smf.extend_from_slice(b"MThd");
    smf.extend_from_slice(&6u32.to_be_bytes());
    smf.extend_from_slice(&1u16.to_be_bytes()); // format 1
    smf.extend_from_slice(&(tracks.len() as u16).to_be_bytes());
    smf.extend_from_slice(&PPQN.to_be_bytes());
    for trk in tracks {
        smf.extend_from_slice(b"MTrk");
        smf.extend_from_slice(&(trk.len() as u32).to_be_bytes());
        smf.extend_from_slice(&trk);
    }
    smf
}

fn push_vlq(buf: &mut Vec<u8>, mut val: u32) {
    let mut tmp = [0u8; 5];
    let mut i = 0;
    tmp[i] = (val & 0x7f) as u8;
    val >>= 7;
    while val > 0 {
        i += 1;
        tmp[i] = ((val & 0x7f) as u8) | 0x80;
        val >>= 7;
    }
    for j in (0..=i).rev() {
        buf.push(tmp[j]);
    }
}

fn encode_tempo_track(bpm_us: u32) -> Vec<u8> {
    let mut data = Vec::new();
    push_vlq(&mut data, 0);
    data.extend_from_slice(&[0xff, 0x51, 0x03]);
    data.push(((bpm_us >> 16) & 0xff) as u8);
    data.push(((bpm_us >> 8) & 0xff) as u8);
    data.push((bpm_us & 0xff) as u8);
    push_vlq(&mut data, 0);
    data.extend_from_slice(&[0xff, 0x2f, 0x00]);
    data
}

fn encode_note_track(name: &str, ch: u8, program: u8, notes: &[(u32, u32, u8, u8)]) -> Vec<u8> {
    let mut data = Vec::new();
    // Track name meta event
    push_vlq(&mut data, 0);
    data.extend_from_slice(&[0xff, 0x03]);
    push_vlq(&mut data, name.len() as u32);
    data.extend_from_slice(name.as_bytes());
    if ch != 9 {
        push_vlq(&mut data, 0);
        data.extend_from_slice(&[0xc0 | (ch & 0x0f), program & 0x7f]);
    }

    let mut events: Vec<(u32, u8, u8, u8)> = Vec::with_capacity(notes.len() * 2);
    for &(s, e, p, vel) in notes {
        events.push((s, 0x90 | (ch & 0x0f), p, vel));
        events.push((e, 0x80 | (ch & 0x0f), p, 0));
    }
    // Sort by tick, Note Off before Note On at the same tick.
    events.sort_by_key(|&(t, st, p, _)| (t, (st & 0xf0) == 0x90, p));

    let mut prev_t = 0u32;
    for (t, st, d1, d2) in events {
        push_vlq(&mut data, t.saturating_sub(prev_t));
        prev_t = t;
        data.extend_from_slice(&[st, d1, d2]);
    }
    push_vlq(&mut data, 0);
    data.extend_from_slice(&[0xff, 0x2f, 0x00]);
    data
}

pub fn run_bot(cmd: BotCmd) -> Result<()> {
    match cmd {
        BotCmd::CheckConfig => {
            let settings = ytp_bot::Settings::from_env();
            let report = settings.check_config();
            for line in report {
                println!("{line}");
            }
        }
    }
    Ok(())
}
