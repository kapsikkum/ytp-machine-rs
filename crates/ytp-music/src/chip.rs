//! A uniform way to ask any of the emulated chips for a note.
//!
//! Every chip is deterministic: the same [`NoteEvent`] always renders to the
//! same samples (the only randomness anywhere, the Mega Drive's noise-drum
//! samples, is generated from fixed seeds exactly as the Python app does).

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use crate::sid::Model;
use crate::{gb, nes, opl, sid, sms, snes, ym2612};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ChipCacheKey {
    chip_id: &'static str,
    voice: &'static str,
    hz_bits: u64,
    dur_bits: u64,
    vel_bits: u64,
    program: Option<u8>,
    drum_key: Option<u8>,
    sr: u32,
}

struct ChipNoteCache {
    entries: HashMap<ChipCacheKey, (u64, Arc<Vec<f32>>)>,
    bytes: usize,
    tick: u64,
}

impl ChipNoteCache {
    const BUDGET: usize = 16 * 1024 * 1024;
    const MAX_ENTRIES: usize = 1024;
    const MAX_ENTRY_BYTES: usize = 2 * 1024 * 1024;

    fn new() -> Self {
        Self { entries: HashMap::new(), bytes: 0, tick: 0 }
    }

    fn get(&mut self, key: &ChipCacheKey) -> Option<Arc<Vec<f32>>> {
        let entry = self.entries.get_mut(key)?;
        self.tick += 1;
        entry.0 = self.tick;
        Some(Arc::clone(&entry.1))
    }

    fn insert(&mut self, key: ChipCacheKey, val: Arc<Vec<f32>>) {
        let size = val.len() * std::mem::size_of::<f32>();
        if size == 0 || size > Self::MAX_ENTRY_BYTES {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= old.1.len() * std::mem::size_of::<f32>();
        }
        while !self.entries.is_empty() && (self.bytes + size > Self::BUDGET || self.entries.len() >= Self::MAX_ENTRIES)
        {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| *k)
                .unwrap();
            if let Some((_, old)) = self.entries.remove(&oldest) {
                self.bytes -= old.len() * std::mem::size_of::<f32>();
            }
        }
        self.tick += 1;
        self.bytes += size;
        self.entries.insert(key, (self.tick, val));
    }
}

fn note_cache() -> &'static Mutex<ChipNoteCache> {
    static CACHE: OnceLock<Mutex<ChipNoteCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ChipNoteCache::new()))
}

/// Clear the process-wide rendered chip note cache (plus OPL's cache).
pub fn clear_note_cache() {
    if let Ok(mut c) = note_cache().lock() {
        c.entries.clear();
        c.bytes = 0;
        c.tick = 0;
    }
    opl::clear_note_cache();
}

#[inline]
fn norm_f64_bits(x: f64) -> u64 {
    if x == 0.0 {
        0
    } else {
        x.to_bits()
    }
}

fn make_key(
    chip_id: &'static str,
    voice: &'static str,
    n: &NoteEvent,
    program: Option<u8>,
    drum_key: Option<u8>,
    ignore_hz: bool,
) -> Option<ChipCacheKey> {
    if !n.hz.is_finite() || !n.duration.is_finite() || !n.level.is_finite() {
        return None;
    }
    Some(ChipCacheKey {
        chip_id,
        voice,
        hz_bits: if ignore_hz { 0 } else { norm_f64_bits(n.hz) },
        dur_bits: norm_f64_bits(n.duration),
        vel_bits: norm_f64_bits(n.level),
        program,
        drum_key,
        sr: n.sample_rate,
    })
}

fn cached_render<F>(key: Option<ChipCacheKey>, render: F) -> Vec<f32>
where
    F: FnOnce() -> Vec<f32>,
{
    let Some(key) = key else {
        return render();
    };
    if let Ok(mut c) = note_cache().lock() {
        if let Some(hit) = c.get(&key) {
            return (*hit).clone();
        }
    }
    let rendered = render();
    if let Ok(mut c) = note_cache().lock() {
        c.insert(key, Arc::new(rendered.clone()));
    }
    rendered
}

/// One note to render.
#[derive(Clone, Debug)]
pub struct NoteEvent {
    /// Pitch in Hz. Drum voices carry their own pitch and ignore it.
    pub hz: f64,
    /// How long the key is held, in seconds. Chips may ring on past this
    /// (releases, echo); the returned buffer is as long as the note needs.
    pub duration: f64,
    /// Velocity as a 0..1 level.
    pub level: f64,
    /// Output sample rate.
    pub sample_rate: u32,
    /// General MIDI program, picks the patch on the OPL and SNES chips.
    pub program: Option<u8>,
    /// General MIDI drum key, picks the percussion patch on the OPL and SNES chips.
    pub drum_key: Option<u8>,
}

impl NoteEvent {
    pub fn new(hz: f64, duration: f64) -> Self {
        NoteEvent { hz, duration, level: 1.0, sample_rate: crate::SR, program: None, drum_key: None }
    }

    pub fn from_midi(midi: f64, duration: f64) -> Self {
        Self::new(crate::pitch::midi_to_hz(midi), duration)
    }

    /// The MIDI note number of `hz` (69 = A4 = 440 Hz), or 60 when there is no pitch.
    pub fn midi_note(&self) -> f64 {
        if self.hz > 0.0 {
            69.0 + 12.0 * (self.hz / 440.0).log2()
        } else {
            60.0
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChipError {
    UnknownVoice { chip: &'static str, voice: String },
}

impl fmt::Display for ChipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChipError::UnknownVoice { chip, voice } => write!(f, "{chip} has no voice named {voice:?}"),
        }
    }
}

impl std::error::Error for ChipError {}

/// A sound chip. `render` returns mono float32 samples at `note.sample_rate`.
pub trait Chip: Send + Sync {
    /// Short machine id: `nes`, `gb`, `sms`, `sid`, `opl2`, `opl3`, `md`, `snes`.
    fn id(&self) -> &'static str;
    /// Human name.
    fn name(&self) -> &'static str;
    /// The voices this chip offers (tone names).
    fn voices(&self) -> Vec<&'static str>;
    /// Render *voice* playing *note*.
    fn render(&self, voice: &str, note: &NoteEvent) -> Result<Vec<f32>, ChipError>;
}

pub struct Nes;
pub struct GameBoy;
pub struct Sms;
pub struct Sid {
    pub model: Model,
}
pub struct Opl {
    pub opl3: bool,
}
pub struct Ym2612;
pub struct Snes;

fn unknown(chip: &'static str, voice: &str) -> ChipError {
    ChipError::UnknownVoice { chip, voice: voice.to_string() }
}

impl Chip for Nes {
    fn id(&self) -> &'static str {
        "nes"
    }
    fn name(&self) -> &'static str {
        "NES 2A03"
    }
    fn voices(&self) -> Vec<&'static str> {
        nes::VOICES.iter().map(|v| v.name).collect()
    }
    fn render(&self, voice: &str, n: &NoteEvent) -> Result<Vec<f32>, ChipError> {
        let v = nes::voice(voice).ok_or_else(|| unknown("nes", voice))?;
        let key = make_key(self.id(), v.name, n, None, None, v.base_hz != 0.0);
        Ok(cached_render(key, || nes::render_note(v, n.hz, n.duration, n.sample_rate, n.level)))
    }
}

impl Chip for GameBoy {
    fn id(&self) -> &'static str {
        "gb"
    }
    fn name(&self) -> &'static str {
        "Game Boy"
    }
    fn voices(&self) -> Vec<&'static str> {
        gb::VOICES.iter().map(|v| v.name).collect()
    }
    fn render(&self, voice: &str, n: &NoteEvent) -> Result<Vec<f32>, ChipError> {
        let v = gb::voice(voice).ok_or_else(|| unknown("gb", voice))?;
        let key = make_key(self.id(), v.name, n, None, None, v.base_hz != 0.0);
        Ok(cached_render(key, || gb::render_note(v, n.hz, n.duration, n.sample_rate, n.level)))
    }
}

impl Chip for Sms {
    fn id(&self) -> &'static str {
        "sms"
    }
    fn name(&self) -> &'static str {
        "Master System SN76489"
    }
    fn voices(&self) -> Vec<&'static str> {
        sms::VOICES.iter().map(|v| v.name).collect()
    }
    fn render(&self, voice: &str, n: &NoteEvent) -> Result<Vec<f32>, ChipError> {
        let v = sms::voice(voice).ok_or_else(|| unknown("sms", voice))?;
        let key = make_key(self.id(), v.name, n, None, None, v.base_hz != 0.0);
        Ok(cached_render(key, || sms::render_note(v, n.hz, n.duration, n.sample_rate, n.level)))
    }
}

impl Chip for Sid {
    fn id(&self) -> &'static str {
        if self.model == Model::Mos6581 {
            "sid"
        } else {
            "sid8580"
        }
    }
    fn name(&self) -> &'static str {
        "Commodore 64 SID"
    }
    fn voices(&self) -> Vec<&'static str> {
        sid::VOICES.iter().map(|v| v.name).collect()
    }
    fn render(&self, voice: &str, n: &NoteEvent) -> Result<Vec<f32>, ChipError> {
        let v = sid::voice(voice).ok_or_else(|| unknown("sid", voice))?;
        let key = make_key(self.id(), v.name, n, None, None, v.base_hz != 0.0);
        Ok(cached_render(key, || {
            sid::render_note(v, n.hz, n.duration, n.sample_rate, n.level, self.model, 0.3)
        }))
    }
}

impl Chip for Opl {
    fn id(&self) -> &'static str {
        if self.opl3 {
            "opl3"
        } else {
            "opl2"
        }
    }
    fn name(&self) -> &'static str {
        if self.opl3 {
            "OPL3 (YMF262)"
        } else {
            "OPL2 (YM3812)"
        }
    }
    fn voices(&self) -> Vec<&'static str> {
        vec![self.id()]
    }
    /// The voice is the chip itself; the patch comes from `program` / `drum_key`.
    fn render(&self, voice: &str, n: &NoteEvent) -> Result<Vec<f32>, ChipError> {
        if voice != self.id() {
            return Err(unknown(self.id(), voice));
        }
        let inst = opl::instrument_for(n.program, n.drum_key);
        Ok(opl::render_note(inst, n.midi_note(), n.duration, n.sample_rate, n.level, self.opl3, 0.25))
    }
}

impl Chip for Ym2612 {
    fn id(&self) -> &'static str {
        "md"
    }
    fn name(&self) -> &'static str {
        "Mega Drive YM2612"
    }
    fn voices(&self) -> Vec<&'static str> {
        ym2612::patches().iter().map(|p| p.name).collect()
    }
    fn render(&self, voice: &str, n: &NoteEvent) -> Result<Vec<f32>, ChipError> {
        let p = ym2612::patch_by_name(voice).ok_or_else(|| unknown("md", voice))?;
        let key = make_key(self.id(), p.name, n, None, None, p.base_hz != 0.0);
        Ok(cached_render(key, || {
            ym2612::render_note(p, n.hz, n.duration, n.sample_rate, n.level, 0.18)
        }))
    }
}

impl Chip for Snes {
    fn id(&self) -> &'static str {
        "snes"
    }
    fn name(&self) -> &'static str {
        "SNES S-DSP"
    }
    fn voices(&self) -> Vec<&'static str> {
        vec!["snes"]
    }
    fn render(&self, voice: &str, n: &NoteEvent) -> Result<Vec<f32>, ChipError> {
        if voice != "snes" {
            return Err(unknown("snes", voice));
        }
        let key = make_key(self.id(), "snes", n, n.program, n.drum_key, n.drum_key.is_some());
        Ok(cached_render(key, || {
            let inst = snes::instrument_for(n.program, n.drum_key);
            let note = n.drum_key.map(|k| k as f64).unwrap_or_else(|| n.midi_note());
            snes::render_note(inst, note, n.duration, n.sample_rate, n.level, 0.35)
        }))
    }
}

/// The chip for a machine id (`nes`, `gb`, `gbc`, `sms`, `sid`, `sid8580`, `opl2`, `opl3`, `md`, `snes`).
pub fn chip_for(machine: &str) -> Option<Box<dyn Chip>> {
    Some(match machine {
        "nes" => Box::new(Nes),
        "gb" | "gbc" => Box::new(GameBoy),
        "sms" => Box::new(Sms),
        "sid" => Box::new(Sid { model: Model::Mos6581 }),
        "sid8580" => Box::new(Sid { model: Model::Mos8580 }),
        "opl2" => Box::new(Opl { opl3: false }),
        "opl3" => Box::new(Opl { opl3: true }),
        "md" => Box::new(Ym2612),
        "snes" => Box::new(Snes),
        _ => return None,
    })
}

/// Every chip, one per machine id.
pub fn all_chips() -> Vec<Box<dyn Chip>> {
    ["nes", "gb", "sms", "sid", "opl2", "opl3", "md", "snes"].iter().filter_map(|m| chip_for(m)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opl3_repeated_notes_4_tracks_deterministic() {
        let chip = chip_for("opl3").unwrap();
        opl::clear_note_cache();
        let mut first_pass = Vec::new();
        for track in 0..4u8 {
            for j in 0..48usize {
                let midi = 48.0 + track as f64 * 5.0 + (j % 9) as f64;
                let mut ev = NoteEvent::from_midi(midi, 0.0625);
                ev.program = Some(track * 16);
                ev.level = 90.0 / 127.0;
                first_pass.push(chip.render("opl3", &ev).unwrap());
            }
        }
        // Second pass hits cache for every note; bits must be identical.
        for track in 0..4u8 {
            for j in 0..48usize {
                let midi = 48.0 + track as f64 * 5.0 + (j % 9) as f64;
                let mut ev = NoteEvent::from_midi(midi, 0.0625);
                ev.program = Some(track * 16);
                ev.level = 90.0 / 127.0;
                let second = chip.render("opl3", &ev).unwrap();
                let idx = track as usize * 48 + j;
                assert_eq!(
                    second.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    first_pass[idx].iter().map(|v| v.to_bits()).collect::<Vec<_>>()
                );
            }
        }
    }

    #[test]
    fn chip_note_cache_bit_identical_for_all_chips() {
        clear_note_cache();
        let cases: &[(&str, &str)] = &[
            ("nes", "pulse"),
            ("nes", "nes-snare"),
            ("nes", "nes-kick"),
            ("gb", "gb-pulse"),
            ("sms", "psg"),
            ("sid", "sid-lead"),
            ("sid8580", "sid-lead"),
            ("md", "lead"),
            ("md", "md-snare"),
            ("snes", "snes"),
        ];
        for (machine, voice) in cases {
            let chip = chip_for(machine).unwrap();
            let mut ev = NoteEvent::from_midi(60.0, 0.06);
            ev.program = Some(0);
            ev.level = 0.75;
            let first = chip.render(voice, &ev).unwrap();
            let second = chip.render(voice, &ev).unwrap();
            assert_eq!(
                first.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                second.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                "{machine}/{voice} cache hit mismatch"
            );
        }

        // SID 6581 vs 8580 must not collide (filtered voices differ by chip model).
        let ev = NoteEvent::from_midi(60.0, 0.06);
        let s6581 = chip_for("sid").unwrap().render("sid-bass", &ev).unwrap();
        let s8580 = chip_for("sid8580").unwrap().render("sid-bass", &ev).unwrap();
        assert_ne!(
            s6581.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            s8580.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );

        // SNES program and drum_key must not collide.
        let snes = chip_for("snes").unwrap();
        let mut p0 = NoteEvent::from_midi(60.0, 0.05);
        p0.program = Some(0);
        let mut p40 = NoteEvent::from_midi(60.0, 0.05);
        p40.program = Some(40);
        let mut d38 = NoteEvent::from_midi(60.0, 0.05);
        d38.drum_key = Some(38);
        assert_ne!(
            snes.render("snes", &p0).unwrap().iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            snes.render("snes", &p40).unwrap().iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
        assert_ne!(
            snes.render("snes", &p0).unwrap().iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            snes.render("snes", &d38).unwrap().iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
    }
}
