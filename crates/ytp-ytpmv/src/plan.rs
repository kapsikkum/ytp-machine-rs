//! A song's render plan as a timeline [`Project`]: one track per part, one
//! clip per note, without synthesising or drawing anything.
//!
//! The tracks are a readout of the generator (`Track::generated`): playing the
//! project runs the song renderer again with each track's mute, solo and
//! volume applied to its part, so the render is the one the plan came from.

use ytp_core::{Clip, ClipNote, ClipSource, Effect, Generator, GeneratorKind, Project, SynthNote, Track, TrackKind};
use ytp_music::music::{Note, Song};

use crate::mix::{plan_song, Prepared};
use crate::{round_to, FPS};

/// A track id from a part id: ids are `[A-Za-z0-9_-]` in the model.
pub fn track_id(part: &str) -> String {
    let id: String = part
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .take(56)
        .collect();
    if id.is_empty() {
        "part".into()
    } else {
        id
    }
}

/// Loudness of a note struck at `velocity`, relative to full, in dB.
fn velocity_db(velocity: u8) -> f64 {
    20.0 * (0.35 + 0.65 * velocity as f64 / 127.0).log10()
}

/// `request` is what the render would be asked (`{midi_id, parts, options,
/// voice}`); it goes into the project so the song can be rendered again.
pub fn plan_project(prep: &Prepared, name: &str, request: serde_json::Value) -> Result<Project, String> {
    let mut project = Project::new(name);
    project.width = prep.out_size.0 as u32;
    project.height = prep.out_size.1 as u32;
    project.fps = FPS as f64;
    project.generator = Some(Generator { kind: GeneratorKind::Ytpmv, request, seed: String::new() });
    let shown: std::collections::HashSet<&str> = prep.tiles.iter().map(|t| t.id.as_str()).collect();
    let total: usize = prep.song.parts.iter().map(|p| p.notes.len()).sum();
    if total > ytp_core::timeline::MAX_CLIPS {
        return Err(format!("this song has {total} notes; a project holds at most {}", ytp_core::timeline::MAX_CLIPS));
    }
    for (part_id, notes) in plan_song(prep) {
        let Some(part) = prep.song.part(&part_id) else { continue };
        let s = &prep.settings[&part_id];
        let chip = prep.chip_parts.contains(&part_id);
        let samples = prep.sample_of.get(&part_id);
        let id = track_id(&part_id);
        let kind = if !chip && shown.contains(part_id.as_str()) { TrackKind::Video } else { TrackKind::Audio };
        let mut track = Track::new(&id, kind, &part.name);
        track.mute = s.mute || !prep.playing.contains(&part_id);
        track.volume = s.volume.clamp(0.0, 4.0);
        track.part = Some(part_id.clone());
        track.generated = true;
        for (k, n) in notes.iter().enumerate() {
            let cid = format!("{id}-{k}");
            let mut effects = Vec::new();
            let source = if chip {
                ClipSource::Synth {
                    chip: s.tone.clone(),
                    notes: vec![SynthNote { start: 0.0, dur: round_to(n.dur, 5), pitch: n.midi.clamp(0, 127) as u8, velocity: n.velocity.min(127) }],
                }
            } else {
                let sample = samples.and_then(|v| v.get(n.take % v.len().max(1)));
                let (offset, len, native) = sample
                    .map(|smp| (smp.offset, smp.duration(), smp.voice.info.midi))
                    .unwrap_or((0.0, n.dur, None));
                if let (Some(native), false) = (native, part.is_drums()) {
                    let semis = n.midi as f64 - native;
                    if semis.abs() > 1e-6 {
                        effects.push(Effect::Pitch { semitones: round_to(semis, 3).clamp(-48.0, 48.0) });
                    }
                }
                ClipSource::CorpusClip {
                    corpus: s.corpus.clone(),
                    clip_id: None,
                    file: None,
                    word: s.text.clone(),
                    take: Some(n.take as u32),
                    in_: round_to(offset, 4),
                    out: round_to((offset + len).max(offset + 0.001), 4),
                }
            };
            let db = velocity_db(n.velocity);
            if db.abs() > 0.05 {
                effects.push(Effect::Volume { db: round_to(db, 2) });
            }
            if n.flip {
                effects.push(Effect::Mirror);
            }
            track.clips.push(Clip {
                id: cid,
                start: round_to(n.start, 5),
                duration: round_to(n.dur, 5).max(0.001),
                source,
                effects,
                label: None,
                caption: None,
                place: None,
                note: Some(ClipNote { pitch: n.raw_pitch, velocity: n.velocity.min(127) }),
            });
        }
        project.tracks.push(track);
    }
    project.validate()?;
    Ok(project)
}

fn clip_pitch_velocity(c: &Clip) -> Option<(u8, u8)> {
    c.note.map(|n| (n.pitch.min(127), n.velocity.min(127))).or_else(|| match &c.source {
        ClipSource::Synth { notes, .. } => notes.first().map(|n| (n.pitch.min(127), n.velocity.min(127))),
        _ => None,
    })
}

/// Apply per-note edits from a generated [`Project`]'s tracks onto a cloned
/// [`Song`], converting project timeline seconds back to song seconds by
/// `speed`. Legacy tracks whose clips lack note metadata are left untouched.
pub fn apply_project_notes(song: &Song, project: &Project, speed: f64) -> Song {
    let mut out = song.clone();
    let speed = if speed.is_finite() && speed > 0.0 { speed } else { 1.0 };
    for t in project.tracks.iter().filter(|t| t.generated) {
        let Some(pid) = t.part.as_deref() else { continue };
        let Some(part) = out.parts.iter_mut().find(|p| p.id == pid) else { continue };
        if t.clips.is_empty() {
            part.notes.clear();
            continue;
        }
        // Only clips that carry a note are part of the edit; a clip without
        // one is a rest. A track with no note-bearing clip at all is legacy
        // and keeps the song's original notes.
        let mut notes: Vec<Note> = t
            .clips
            .iter()
            .filter_map(|c| {
                let (pitch, velocity) = clip_pitch_velocity(c)?;
                Some(Note {
                    start: (c.start * speed).max(0.0),
                    dur: (c.duration * speed).max(0.001),
                    pitch,
                    velocity,
                })
            })
            .collect();
        if !notes.is_empty() {
            notes.sort_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.pitch.cmp(&b.pitch)));
            part.notes = notes;
        }
    }
    let max_end = out
        .parts
        .iter()
        .flat_map(|p| p.notes.iter())
        .map(|n| n.start + n.dur)
        .fold(0.0_f64, f64::max);
    if max_end > 0.0 {
        out.duration = max_end;
    }
    out
}

/// Deterministic JSON fingerprint of all generated tracks' note data so preview
/// cache keys reflect per-note edits (add, remove, move, resize, pitch,
/// velocity).
pub fn song_notes_fingerprint(project: &Project) -> serde_json::Value {
    let tracks: Vec<serde_json::Value> = project
        .tracks
        .iter()
        .filter(|t| t.generated)
        .filter_map(|t| {
            let part = t.part.as_deref()?;
            let mut notes: Vec<(f64, f64, u8, u8)> = t
                .clips
                .iter()
                .filter_map(|c| {
                    let (pitch, velocity) = clip_pitch_velocity(c)?;
                    let start = round_to(c.start, 5) + 0.0;
                    let dur = round_to(c.duration, 5) + 0.0;
                    Some((start, dur, pitch, velocity))
                })
                .collect();
            notes.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.2.cmp(&b.2))
                    .then_with(|| a.1.total_cmp(&b.1))
                    .then_with(|| a.3.cmp(&b.3))
            });
            let encoded: Vec<serde_json::Value> =
                notes.into_iter().map(|(s, d, p, v)| serde_json::json!([s, d, p, v])).collect();
            Some(serde_json::json!([part, encoded]))
        })
        .collect();
    serde_json::Value::Array(tracks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ytp_music::music::Part;

    fn sample_song() -> Song {
        Song {
            parts: vec![
                Part {
                    id: "p1".into(),
                    name: "Lead".into(),
                    track: 1,
                    channel: 0,
                    program: Some(80),
                    notes: vec![
                        Note { start: 0.0, dur: 0.5, pitch: 60, velocity: 100 },
                        Note { start: 0.5, dur: 0.5, pitch: 64, velocity: 90 },
                    ],
                    role: "lead".into(),
                    drum_group: None,
                    pan: None,
                },
                Part {
                    id: "p2".into(),
                    name: "Bass".into(),
                    track: 2,
                    channel: 1,
                    program: Some(33),
                    notes: vec![Note { start: 0.0, dur: 1.0, pitch: 36, velocity: 110 }],
                    role: "bass".into(),
                    drum_group: None,
                    pan: None,
                },
            ],
            duration: 1.0,
            bpm: 120.0,
            time_signature: (4, 4),
            key: "C major".into(),
            key_confidence: 0.9,
            title: "Test".into(),
            tempo_changes: 0,
        }
    }

    fn corpus_clip(id: &str, start: f64, duration: f64, note: Option<ClipNote>) -> Clip {
        Clip {
            id: id.into(),
            start,
            duration,
            source: ClipSource::CorpusClip {
                corpus: "voice".into(),
                clip_id: None,
                file: None,
                word: Some("ah".into()),
                take: Some(0),
                in_: 0.0,
                out: 0.5,
            },
            effects: vec![],
            label: None,
            caption: None,
            place: None,
            note,
        }
    }

    fn song_project_with_clips(p1_clips: Vec<Clip>, p2_clips: Vec<Clip>) -> Project {
        let mut p = Project::new("Song");
        let mut t1 = Track::new("p1", TrackKind::Audio, "Lead");
        t1.generated = true;
        t1.part = Some("p1".into());
        t1.clips = p1_clips;
        let mut t2 = Track::new("p2", TrackKind::Audio, "Bass");
        t2.generated = true;
        t2.part = Some("p2".into());
        t2.clips = p2_clips;
        p.tracks = vec![t1, t2];
        p
    }

    #[test]
    fn apply_project_notes_edits_adds_and_deletes_notes() {
        let song = sample_song();
        let proj = song_project_with_clips(
            vec![
                // Edited pitch, velocity, start, duration.
                corpus_clip("n1", 0.25, 0.4, Some(ClipNote { pitch: 67, velocity: 120 })),
                // Deleted original second note (64), added two new notes out of order.
                corpus_clip("n3", 1.25, 0.5, Some(ClipNote { pitch: 72, velocity: 80 })),
                corpus_clip("n2", 0.75, 0.3, Some(ClipNote { pitch: 69, velocity: 110 })),
            ],
            vec![corpus_clip("b0", 0.0, 1.0, Some(ClipNote { pitch: 36, velocity: 110 }))],
        );

        let edited = apply_project_notes(&song, &proj, 1.0);
        let lead = edited.part("p1").unwrap();
        assert_eq!(
            lead.notes,
            vec![
                Note { start: 0.25, dur: 0.4, pitch: 67, velocity: 120 },
                Note { start: 0.75, dur: 0.3, pitch: 69, velocity: 110 },
                Note { start: 1.25, dur: 0.5, pitch: 72, velocity: 80 },
            ]
        );
        assert!((edited.duration - 1.75).abs() < 1e-9);
    }

    #[test]
    fn apply_project_notes_scales_times_back_by_speed() {
        let song = sample_song();
        let proj = song_project_with_clips(
            vec![corpus_clip("n0", 0.5, 0.25, Some(ClipNote { pitch: 62, velocity: 95 }))],
            vec![corpus_clip("b0", 0.0, 0.5, Some(ClipNote { pitch: 36, velocity: 110 }))],
        );

        let edited = apply_project_notes(&song, &proj, 1.5);
        let lead = edited.part("p1").unwrap();
        assert_eq!(lead.notes.len(), 1);
        assert!((lead.notes[0].start - 0.75).abs() < 1e-9);
        assert!((lead.notes[0].dur - 0.375).abs() < 1e-9);
        assert!((edited.duration - 1.125).abs() < 1e-9);
    }

    #[test]
    fn apply_project_notes_applies_note_bearing_clips_only() {
        let song = sample_song();
        let proj = song_project_with_clips(
            vec![
                corpus_clip("n0", 0.1, 0.2, Some(ClipNote { pitch: 70, velocity: 90 })),
                // A clip without `note` is a rest, not a reason to drop the edit.
                corpus_clip("n1", 0.5, 0.5, None),
            ],
            // No clip on this track carries a note: legacy, notes stay as they were.
            vec![corpus_clip("b0", 0.0, 1.0, None)],
        );

        let edited = apply_project_notes(&song, &proj, 1.0);
        let lead = edited.part("p1").unwrap();
        assert_eq!(
            lead.notes,
            vec![Note { start: 0.1, dur: 0.2, pitch: 70, velocity: 90 }]
        );
        assert_eq!(edited.part("p2").unwrap().notes, song.part("p2").unwrap().notes);
    }

    #[test]
    fn apply_project_notes_clears_part_when_track_clips_empty() {
        let song = sample_song();
        let proj = song_project_with_clips(
            vec![],
            vec![corpus_clip("b0", 0.0, 1.0, Some(ClipNote { pitch: 36, velocity: 110 }))],
        );

        let edited = apply_project_notes(&song, &proj, 1.0);
        assert!(edited.part("p1").unwrap().notes.is_empty());
        assert_eq!(edited.part("p2").unwrap().notes.len(), 1);
    }

    #[test]
    fn song_notes_fingerprint_detects_all_note_edits() {
        let base = song_project_with_clips(
            vec![corpus_clip("n0", 0.0, 0.5, Some(ClipNote { pitch: 60, velocity: 100 }))],
            vec![corpus_clip("b0", 0.0, 1.0, Some(ClipNote { pitch: 36, velocity: 110 }))],
        );
        let fp_base = song_notes_fingerprint(&base);
        assert_eq!(fp_base, song_notes_fingerprint(&base));

        let mut pitch_edit = base.clone();
        pitch_edit.tracks[0].clips[0].note = Some(ClipNote { pitch: 61, velocity: 100 });
        assert_ne!(song_notes_fingerprint(&pitch_edit), fp_base);

        let mut vel_edit = base.clone();
        vel_edit.tracks[0].clips[0].note = Some(ClipNote { pitch: 60, velocity: 80 });
        assert_ne!(song_notes_fingerprint(&vel_edit), fp_base);

        let mut start_edit = base.clone();
        start_edit.tracks[0].clips[0].start = 0.25;
        assert_ne!(song_notes_fingerprint(&start_edit), fp_base);

        let mut dur_edit = base.clone();
        dur_edit.tracks[0].clips[0].duration = 0.75;
        assert_ne!(song_notes_fingerprint(&dur_edit), fp_base);

        let mut add_edit = base.clone();
        add_edit.tracks[0].clips.push(corpus_clip("n1", 0.5, 0.5, Some(ClipNote { pitch: 64, velocity: 100 })));
        assert_ne!(song_notes_fingerprint(&add_edit), fp_base);

        let mut remove_edit = base.clone();
        remove_edit.tracks[0].clips.clear();
        assert_ne!(song_notes_fingerprint(&remove_edit), fp_base);
    }
}
