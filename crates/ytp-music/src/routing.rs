//! Which tone plays which part when a whole song goes through one chip
//! (the pure helpers of `app/ytpmv/render.py`: `which_chip`, `chip_tone`,
//! `bass_line`, `floor_hz`, `octaves_to_fit`).

use crate::channels::sampled_tone;
use crate::music::{Note, Part, Song};
use crate::pitch::midi_to_hz;
use crate::{gb, nes, sid, sms, ym2612};

/// Every chip setting a song can be played through, including `-voice` variants.
pub const CHIPS: &[&str] = &["md", "nes", "sms", "snes", "gb", "gbc", "opl2", "opl3", "sid", "sid8580"];

/// Named instrument banks a chip can be played in: `(machine, flavour)`.
/// A flavour is selected as `<chip>-<flavour>` (e.g. `nes-smb3`, `md-s2`).
pub const FLAVOURS: &[(&str, &str)] = &[
    ("nes", "smb3"),
    ("md", "s2"),
    ("md", "sor2"),
    ("md", "s3k"),
    ("gb", "rby"),
    ("gbc", "rby"),
];

/// The `(machine, flavour)` a chip setting asks for, if it is a known flavour.
pub fn flavour_of(chip: &str) -> Option<(&'static str, &'static str)> {
    let (machine, flavour) = chip.split_once('-')?;
    FLAVOURS
        .iter()
        .find(|(m, f)| *m == machine && *f == flavour)
        .copied()
}

/// Which machine *asked* means, or `None` for none.
pub fn which_chip(asked: &str) -> Option<String> {
    let name = asked.trim().to_lowercase();
    let name = match name.as_str() {
        "megadrive" => "md".to_string(),
        "megadrive-voice" => "md-voice".to_string(),
        "genesis" | "true" | "on" | "yes" => "md".to_string(),
        other => match other.strip_prefix("megadrive-") {
            Some(rest) => format!("md-{rest}"),
            None => other.to_string(),
        },
    };
    let machine = name.split('-').next().unwrap_or("");
    let ok = CHIPS.contains(&machine)
        && (name == machine || name == format!("{machine}-voice") || flavour_of(&name).is_some());
    ok.then_some(name)
}

/// The synthesising setting to play a song on when there is no voice.
pub fn synth_chip(chip: Option<&str>) -> String {
    chip.unwrap_or("md").split('-').next().unwrap_or("md").to_string()
}

/// The part to treat as the bass when nothing in the song is called one.
pub fn bass_line(song: &Song) -> Option<String> {
    let melodic: Vec<&Part> = song.parts.iter().filter(|p| !p.is_drums() && !p.notes.is_empty()).collect();
    if melodic.is_empty() || melodic.iter().any(|p| p.role == "bass") {
        return None;
    }
    let mut low = melodic[0];
    for p in &melodic {
        if p.median_pitch() < low.median_pitch() {
            low = p;
        }
    }
    (low.role != "lead" && low.median_pitch() < 53.0).then(|| low.id.clone())
}

/// What *part* is played by when the whole song goes through *chip*.
pub fn chip_tone(part: &Part, chip: &str, as_bass: bool, program: Option<u8>, voice_drums: bool) -> String {
    let (machine, mode) = match chip.split_once('-') {
        Some((m, mode)) => (m, mode),
        None => (chip, ""),
    };
    let program = if program.is_none() || part.is_drums() { part.program } else { program };
    if mode == "voice" || (part.is_drums() && voice_drums) {
        return sampled_tone(machine).unwrap_or("dac").to_string();
    }
    let role = if as_bass && !part.is_drums() { "bass" } else { part.role.as_str() };
    let flavour = if mode.is_empty() || mode == "voice" { None } else { Some(mode) };
    match machine {
        "nes" => nes::voice_for_flavour(flavour, role, program)
            .unwrap_or_else(|| nes::voice_for(role, program))
            .name
            .to_string(),
        "sms" => sms::voice_for(role, program).name.to_string(),
        "gb" | "gbc" => gb::voice_for_flavour(flavour, role, program)
            .unwrap_or_else(|| gb::voice_for(role, program))
            .name
            .to_string(),
        "opl2" | "opl3" | "snes" => machine.to_string(),
        "sid" | "sid8580" => sid::voice_for(role, program).name.to_string(),
        _ => ym2612::patch_for_flavour(flavour, role, program)
            .unwrap_or_else(|| ym2612::patch_for(role, program))
            .name
            .to_string(),
    }
}

/// The lowest note *tone* can play, or 0 when it has no such limit.
pub fn floor_hz(tone: &str) -> f64 {
    if let Some(v) = nes::voice(tone) {
        return nes::floor_hz(v);
    }
    if let Some(v) = sms::voice(tone) {
        return sms::floor_hz(v);
    }
    if let Some(v) = gb::voice(tone) {
        return if v.base_hz != 0.0 { 0.0 } else { gb::floor_hz(v.kind) };
    }
    0.0
}

/// Whole octaves to raise a part by so its lowest note is not under *floor*.
pub fn octaves_to_fit(notes: &[Note], floor: f64, shift: i32) -> i32 {
    if floor <= 0.0 || notes.is_empty() {
        return 0;
    }
    let lowest = midi_to_hz(notes.iter().map(|n| n.pitch as i32).min().unwrap() as f64 + shift as f64);
    let mut up = 0;
    while lowest * 2.0f64.powi(up) < floor - 1e-6 && up < 6 {
        up += 1;
    }
    up
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(role: &str) -> Part {
        Part {
            id: "p".into(),
            name: role.into(),
            track: 0,
            channel: 0,
            program: None,
            notes: Vec::new(),
            role: role.into(),
            drum_group: None,
            pan: None,
        }
    }

    #[test]
    fn flavour_chip_names_parse() {
        assert_eq!(which_chip("nes-smb3").as_deref(), Some("nes-smb3"));
        assert_eq!(which_chip("md-s2").as_deref(), Some("md-s2"));
        assert_eq!(which_chip("megadrive-sor2").as_deref(), Some("md-sor2"));
        assert_eq!(which_chip("nes-voice").as_deref(), Some("nes-voice"));
        assert_eq!(which_chip("nes"), Some("nes".into()));
        assert_eq!(which_chip("nes-nope"), None);
        assert_eq!(which_chip("sms-smb3"), None);
        assert_eq!(flavour_of("md-sor2"), Some(("md", "sor2")));
        assert_eq!(flavour_of("nes"), None);
    }

    #[test]
    fn chip_tone_routes_flavours() {
        assert_eq!(chip_tone(&part("lead"), "nes-smb3", false, None, false), "smb3-lead");
        assert_eq!(chip_tone(&part("bass"), "nes-smb3", false, None, false), "smb3-bass");
        assert_eq!(chip_tone(&part("chords"), "nes-smb3", false, None, false), "smb3-chord");
        assert_eq!(chip_tone(&part("drums:kick"), "nes-smb3", false, None, false), "nes-kick");
        assert_eq!(chip_tone(&part("lead"), "md-s2", false, None, false), "s2-lead");
        assert_eq!(chip_tone(&part("bass"), "md-s2", false, None, false), "s2-bass");
        assert_eq!(chip_tone(&part("drums:snare"), "md-s2", false, None, false), "s2-snare");
        assert_eq!(chip_tone(&part("bass"), "md-sor2", false, None, false), "bass");
        assert_eq!(chip_tone(&part("lead"), "md-s3k", false, None, false), "s3k-lead");
        assert_eq!(chip_tone(&part("drums:kick"), "md-s3k", false, None, false), "s3k-kick");
        assert_eq!(chip_tone(&part("lead"), "gb-rby", false, None, false), "rby-lead");
        assert_eq!(chip_tone(&part("bass"), "gbc-rby", false, None, false), "rby-bass");
        assert_eq!(chip_tone(&part("drums:hats"), "md-sor2", false, None, false), "sor2-hat");
        // No flavour: the expressive defaults, unchanged routing.
        assert_eq!(chip_tone(&part("lead"), "nes", false, None, false), "nes-lead");
        assert_eq!(chip_tone(&part("lead"), "md", false, None, false), "lead");
    }
}
