//! Release-mode head-to-head parity benchmarks vs Python (`benchmarks/performance/components.py` / `linux.json`)
//! plus singing/vocoding and 1080p console screen benchmarks.

use std::collections::{HashMap, HashSet};
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Value};
use ytp_music::music::{Note, Part, Song};
use ytp_music::sing::{sing_audio, SingOptions, Span};
use ytp_splice::Pool;
use ytp_ytpmv::mix::{self, Prepared};
use ytp_ytpmv::recommend::Rec;
use ytp_ytpmv::samples::{Bank, Banks};
use ytp_ytpmv::screen;
use ytp_ytpmv::settings::{default_settings_for, Options, PartSettings};
use ytp_ytpmv::song;

const REPEATS: usize = 5;

struct BenchCase {
    name: &'static str,
    python_linux_ms: Option<f64>,
    run: Box<dyn FnMut() -> usize>,
}

fn build_large_song() -> Song {
    let roles = ["lead", "chords", "rhythm"];
    let parts: Vec<Part> = (0..100)
        .map(|i| {
            let notes: Vec<Note> = (0..1000)
                .map(|j| Note {
                    start: j as f64 * 0.1,
                    dur: 0.08,
                    pitch: (48 + (i + j) % 36) as u8,
                    velocity: 90,
                })
                .collect();
            Part {
                id: format!("part-{i}"),
                name: format!("Track {i}"),
                track: i,
                channel: (i % 16) as u8,
                program: Some((i % 128) as u8),
                notes,
                role: roles[i % 3].to_string(),
                drum_group: None,
                pan: None,
            }
        })
        .collect();
    Song {
        parts,
        duration: 100.0,
        bpm: 120.0,
        time_signature: (4, 4),
        key: "C".to_string(),
        key_confidence: 1.0,
        title: "profile".to_string(),
        tempo_changes: 0,
    }
}

fn build_opl3_prepared() -> Prepared {
    let chip_parts: Vec<Part> = (0..4)
        .map(|i| {
            let notes: Vec<Note> = (0..48)
                .map(|j| Note {
                    start: j as f64 / 16.0,
                    dur: 0.0625,
                    pitch: (48 + i * 5 + j % 9) as u8,
                    velocity: 90,
                })
                .collect();
            Part {
                id: i.to_string(),
                name: i.to_string(),
                track: i,
                channel: i as u8,
                program: Some((i * 16) as u8),
                notes,
                role: "rhythm".to_string(),
                drum_group: None,
                pan: None,
            }
        })
        .collect();

    let mut settings: HashMap<String, PartSettings> = HashMap::new();
    let mut sample_of = HashMap::new();
    let mut playing = Vec::new();
    let mut wanted = Vec::new();
    let mut chip_set = HashSet::new();

    for p in &chip_parts {
        let mut s = default_settings_for(p, &Rec::empty(p), "");
        s.tone = "opl3".to_string();
        s.text = Some(String::new());
        s.sustain = "cut".to_string();
        s.program = p.program;
        s.mute = false;
        s.visible = true;
        settings.insert(p.id.clone(), s);
        sample_of.insert(p.id.clone(), Vec::new());
        playing.push(p.id.clone());
        wanted.push(p.id.clone());
        chip_set.insert(p.id.clone());
    }

    let song = Song {
        parts: chip_parts,
        duration: 3.0,
        bpm: 120.0,
        time_signature: (4, 4),
        key: "C".to_string(),
        key_confidence: 1.0,
        title: "opl3".to_string(),
        tempo_changes: 0,
    };

    let opts = Options::from_json(
        &json!({
            "synth": true,
            "balance": false,
            "jitter": false,
            "vary": "off",
            "flip": false
        }),
        3.0,
    );

    Prepared {
        song,
        opts,
        settings,
        chip_parts: chip_set,
        sample_of,
        playing,
        wanted,
        problems: Vec::new(),
        t_from: 0.0,
        t_end: 3.0,
        n_frames: 75, // 3.0 s * 25 fps
        cuts: None,
        tiles: Vec::new(),
        canvas: (320, 200),
        out_size: (1920, 1080),
        audio_only: true,
    }
}

fn build_synthetic_voice(seconds: f64, sr: u32) -> (Vec<f32>, Vec<Span>) {
    let n = (seconds * sr as f64) as usize;
    let mut audio = Vec::with_capacity(n);
    let mut phase = 0.0f64;
    for i in 0..n {
        let t = i as f64 / sr as f64;
        // Slowly gliding voiced fundamental around 180 Hz + harmonics
        let f0 = 180.0 + 25.0 * (2.0 * std::f64::consts::PI * 0.6 * t).sin();
        phase += 2.0 * std::f64::consts::PI * f0 / sr as f64;
        let v = 0.45 * phase.sin() + 0.25 * (2.0 * phase).sin() + 0.12 * (3.0 * phase).sin();
        audio.push(v as f32);
    }
    let spans: Vec<Span> = (0..10)
        .map(|i| Span {
            start: i as f64 * 0.5,
            end: (i as f64 + 0.92) * 0.5,
        })
        .collect();
    (audio, spans)
}

fn main() {
    let large_song = build_large_song();
    let part_ids_64: Vec<String> = large_song.parts[..64].iter().map(|p| p.id.clone()).collect();
    let opl3_prep = build_opl3_prepared();

    let mut banks: Banks = HashMap::new();
    let empty_pool = Arc::new(Pool::default());
    for i in 0..10 {
        let slug = format!("voice-{i}");
        banks.insert(slug.clone(), Arc::new(Bank::new(&slug, Arc::clone(&empty_pool))));
    }
    let payload_300: Vec<Value> = (0..300)
        .map(|i| json!({ "id": i.to_string(), "corpus": format!("voice-{}", i % 10) }))
        .collect();

    let sr = ytp_ytpmv::SR;
    let (voice_5s, spans_5s) = build_synthetic_voice(5.0, sr);
    let sing_opts = SingOptions {
        sing: true,
        vocode: true,
        key: 0,
        shape: 0,
        amount: 1.0,
        vibrato: 0.2,
        cute: 0.0,
        melody: None,
    };
    let marks_5s: Vec<Option<ytp_music::sing::NoteMark>> = vec![None; spans_5s.len()];
    let vocoded_5s: Vec<bool> = vec![false; spans_5s.len()];

    let frame_1080p: Vec<u8> = (0..1920 * 1080)
        .flat_map(|i| [(i % 251) as u8, ((i * 7) % 255) as u8, ((i * 13) % 255) as u8])
        .collect();
    let mut screen_buf: Vec<u8> = Vec::new();

    let mut cases: Vec<BenchCase> = vec![
        BenchCase {
            name: "pronunciation_dictionary",
            python_linux_ms: Some(854.74),
            run: Box::new(|| {
                let tbl = ytp_text::cmudict::build_table();
                black_box(tbl.len())
            }),
        },
        BenchCase {
            name: "midi_metadata_100_tracks_100000_notes",
            python_linux_ms: Some(437.08),
            run: Box::new({
                let song_ref = large_song.clone();
                move || {
                    let v = song::analyse(&song_ref, "profile", &[], "profile", &[], &[]);
                    black_box(v["parts"].as_array().map_or(0, Vec::len))
                }
            }),
        },
        BenchCase {
            name: "timeline_late_64_tracks_100000_notes",
            python_linux_ms: Some(9.81),
            run: Box::new({
                let song_ref = large_song.clone();
                let ids = part_ids_64.clone();
                move || {
                    let v = song::timeline_notes(&song_ref, 95.0, Some(98.0), &ids).unwrap();
                    black_box(v["parts"].as_object().map_or(0, serde_json::Map::len))
                }
            }),
        },
        BenchCase {
            name: "opl3_repeated_notes_4_tracks",
            python_linux_ms: Some(519.84),
            run: Box::new(move || {
                let mixed = mix::mix(&opl3_prep, &|_, _, _| true).unwrap();
                black_box(mixed.stereo.len())
            }),
        },
        BenchCase {
            name: "validate_300_parts_10_corpora",
            python_linux_ms: Some(1.59),
            run: Box::new(move || {
                let got = mix::validate_parts(&payload_300, "voice-0", &banks, false).unwrap();
                black_box(got.len())
            }),
        },
        BenchCase {
            name: "sing_and_vocode_5s",
            python_linux_ms: None,
            run: Box::new(move || {
                let out = sing_audio(&voice_5s, sr, &spans_5s, &sing_opts, &marks_5s, 42, &vocoded_5s);
                black_box(out.len())
            }),
        },
        BenchCase {
            name: "ytpmv_screen_md_1080p_60frames",
            python_linux_ms: None,
            run: Box::new(move || {
                let mut total = 0usize;
                for _ in 0..60 {
                    screen::apply_into(&frame_1080p, 1920, 1080, "md", &mut screen_buf);
                    total += screen_buf.len();
                }
                black_box(total)
            }),
        },
    ];

    let mut timings: Vec<Vec<f64>> = vec![Vec::with_capacity(REPEATS); cases.len()];
    let mut order: Vec<usize> = (0..cases.len()).collect();

    for rep in 0..REPEATS {
        // Deterministic rotation/interleaving across repetitions
        order.rotate_left(1 + (rep % cases.len()));
        for &idx in &order {
            let t0 = Instant::now();
            let sink = (cases[idx].run)();
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            black_box(sink);
            timings[idx].push(ms);
        }
    }

    println!(
        "{:<40} {:>12} {:>12} {:>14} {:>10}",
        "Benchmark", "Rust med ms", "Rust mean ms", "Python med ms", "Speedup"
    );
    println!("{}", "-".repeat(92));
    for (i, case) in cases.iter().enumerate() {
        let mut t = timings[i].clone();
        t.sort_by(|a, b| a.total_cmp(b));
        let med = t[t.len() / 2];
        let mean = t.iter().sum::<f64>() / t.len() as f64;
        match case.python_linux_ms {
            Some(py) => {
                let speedup = py / med;
                println!(
                    "{:<40} {:>12.3} {:>12.3} {:>14.2} {:>9.1}x",
                    case.name, med, mean, py, speedup
                );
            }
            None => {
                println!(
                    "{:<40} {:>12.3} {:>12.3} {:>14} {:>10}",
                    case.name, med, mean, "-", "-"
                );
            }
        }
    }
}
