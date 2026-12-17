//! The NES / Famicom 2A03 (port of `app/ytpmv/nes.py`): two pulses, the
//! triangle, the noise register and the DMC, generated at 4x and filtered down.

use std::sync::OnceLock;

use crate::np;
use crate::util::{self, f32c, FftLen};

pub const CPU: f64 = 1789773.0;
pub const NOISE_PERIODS: [i32; 16] = [4, 8, 16, 32, 64, 96, 128, 160, 202, 254, 380, 508, 762, 1016, 2034, 4068];
pub const DMC_PERIODS: [i32; 16] = [428, 380, 340, 320, 286, 254, 226, 214, 190, 160, 142, 128, 106, 84, 72, 54];
pub const OVERSAMPLE: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Pulse,
    Triangle,
    Noise,
}

#[derive(Clone, Copy, Debug)]
pub struct Voice {
    pub name: &'static str,
    pub about: &'static str,
    pub kind: Kind,
    pub duty: i32,
    pub setting: i32,
    pub mode: i32,
    pub decay: f64,
    pub bend: f64,
    pub bend_time: f64,
    pub base_hz: f64,
    pub transpose: i32,
    pub gain: f64,
    /// Level the amplitude settles to after `env_time` (1 = no envelope).
    pub sustain: f64,
    /// Seconds for the settle from peak to `sustain`; 0 disables it.
    pub env_time: f64,
    /// Seconds of attack ramp at the note's start; 0 = immediate.
    pub attack: f64,
    /// Vibrato depth in cents (0 = none); ramps in over the first ~90 ms.
    pub vib_cents: f64,
    /// SMB3 timbre index (0-7) when this is an SMB3-flavour voice: the note
    /// is shaped by that timbre's per-frame duty/volume envelope instead.
    pub smb3_timbre: Option<u8>,
}

const fn v(name: &'static str, about: &'static str, kind: Kind) -> Voice {
    Voice {
        name,
        about,
        kind,
        duty: 2,
        setting: 8,
        mode: 0,
        decay: 0.0,
        bend: 0.0,
        bend_time: 0.01,
        base_hz: 0.0,
        transpose: 0,
        gain: 1.0,
        sustain: 1.0,
        env_time: 0.0,
        attack: 0.0,
        vib_cents: 0.0,
        smb3_timbre: None,
    }
}

pub static VOICES: &[Voice] = &[
    Voice { duty: 1, ..v("pulse", "a quarter-width square, the NES lead", Kind::Pulse) },
    Voice { duty: 0, ..v("pulse-thin", "an eighth-width square, thin and reedy", Kind::Pulse) },
    Voice { duty: 2, ..v("pulse-full", "a half-width square, round and hollow", Kind::Pulse) },
    v("triangle", "the triangle bass, on or off and nothing between", Kind::Triangle),
    // Expressive variants: same waves with a settle/vibrato so held notes
    // are not flat. The plain voices above stay bit-exact for parity.
    Voice {
        sustain: 0.85,
        env_time: 0.04,
        ..v("nes-bass", "triangle bass with a soft settle", Kind::Triangle)
    },
    Voice {
        duty: 1,
        sustain: 0.68,
        env_time: 0.12,
        vib_cents: 16.0,
        ..v("nes-lead", "quarter-width square, decaying with vibrato: the melody voice", Kind::Pulse)
    },
    Voice {
        duty: 2,
        sustain: 0.80,
        env_time: 0.08,
        attack: 0.002,
        ..v("nes-chord", "half-width square settled for chord stabs", Kind::Pulse)
    },
    Voice {
        duty: 2,
        sustain: 0.90,
        env_time: 0.30,
        attack: 0.06,
        ..v("nes-pad", "half-width square swelling slowly, for pads", Kind::Pulse)
    },
    Voice {
        duty: 0,
        sustain: 0.50,
        env_time: 0.05,
        ..v("nes-arp", "eighth-width square, plucky and short, for arpeggios", Kind::Pulse)
    },
    // ── SMB3 flavour: the game's own timbre envelopes (see SMB3_TIMBRES).
    Voice {
        smb3_timbre: Some(1),
        ..v("smb3-lead", "SMB3 lead: timbre 1, 25% square with its plucky decay", Kind::Pulse)
    },
    Voice {
        sustain: 0.80,
        env_time: 0.05,
        ..v("smb3-bass", "SMB3 bass: triangle with a soft settle", Kind::Triangle)
    },
    Voice {
        smb3_timbre: Some(4),
        ..v("smb3-backup", "SMB3 backing: timbre 4, Overworld harmony", Kind::Pulse)
    },
    Voice {
        smb3_timbre: Some(0),
        ..v("smb3-chord", "SMB3 chords: timbre 0, sustained half-width square", Kind::Pulse)
    },
    Voice { setting: 10, decay: 0.035, ..v("smb3-snare", "SMB3 noise preset 2: short burst", Kind::Noise) },
    Voice { setting: 3, decay: 0.035, ..v("smb3-hat", "SMB3 noise preset 1: dry tick", Kind::Noise) },
    Voice { setting: 2, decay: 0.16, ..v("smb3-cymbal", "SMB3 noise preset 3: longer wash", Kind::Noise) },
    Voice {
        duty: 2,
        decay: 0.10,
        bend: 26.0,
        bend_time: 0.013,
        base_hz: 62.0,
        ..v("nes-kick", "a pulse dropped hard, the NES kick", Kind::Pulse)
    },
    Voice { setting: 5, decay: 0.13, ..v("nes-snare", "noise, cut short", Kind::Noise) },
    Voice { setting: 1, decay: 0.035, ..v("nes-hat", "noise, cut very short", Kind::Noise) },
    Voice {
        duty: 2,
        decay: 0.16,
        bend: 14.0,
        bend_time: 0.03,
        base_hz: 110.0,
        ..v("nes-tom", "a pulse dropped less hard", Kind::Pulse)
    },
    Voice { setting: 0, decay: 0.45, ..v("nes-cymbal", "noise, left to ring", Kind::Noise) },
    Voice {
        setting: 3,
        mode: 1,
        decay: 0.05,
        ..v("nes-perc", "a tick off the short shift register", Kind::Noise)
    },
];

pub const DRUMS: &[(&str, &str)] = &[
    ("kick", "nes-kick"),
    ("snare", "nes-snare"),
    ("hats", "nes-hat"),
    ("toms", "nes-tom"),
    ("cymbals", "nes-cymbal"),
    ("perc", "nes-perc"),
];

pub fn voice(name: &str) -> Option<&'static Voice> {
    VOICES.iter().find(|v| v.name == name)
}

/// The shift register's output over one full cycle.
pub fn noise_bits(mode: i32) -> &'static [f32] {
    static LONG: OnceLock<Vec<f32>> = OnceLock::new();
    static SHORT: OnceLock<Vec<f32>> = OnceLock::new();
    let cell = if mode != 0 { &SHORT } else { &LONG };
    cell.get_or_init(|| {
        let tap = if mode != 0 { 6 } else { 1 };
        let mut reg: u32 = 1;
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        while seen.insert(reg) {
            out.push(((!reg) & 1) as f32);
            reg = (reg >> 1) | (((reg ^ (reg >> tap)) & 1) << 14);
        }
        out
    })
}

/// The 11-bit divider the chip would be set to for *hz*.
pub fn timer(hz: f64, div: f64) -> i64 {
    if hz <= 0.0 {
        return 2047;
    }
    np::clip(np::round_even(CPU / (div * hz) - 1.0), 0.0, 2047.0) as i64
}

/// SMB3 timbre envelopes, transcribed from the SMB3 music-format spec
/// (RetroDocs): per-frame (duty digit, hex volume) pairs, short variant for
/// notes under 19 frames, long otherwise. Timbre 6 duplicates timbre 1.
const SMB3_TIMBRES: [((&str, &str), (&str, &str)); 8] = [
    (
        ("01002222222222222222222", "a8756655555555555555420"),
        (
            concat!("01002", "2222222222", "2222222222", "2222222222", "2222222222", "2222222222", "222222222"),
            "a875665555555555555555555555555555555555555555555555555555555420",
        ),
    ),
    (
        ("01111111111111111111111", "a9765432211100000000000"),
        (
            concat!("01", "1111111111", "1111111111", "1111111111", "1111111111", "1111111111", "1111111111", "11"),
            "a987665544333222111111000000000000000000000000000000000000000000",
        ),
    ),
    (
        ("22222222222222222222222", "89aa9875311100000000000"),
        (
            concat!("2222222222", "2222222222", "2222222222", "2222222222", "2222222222", "2222222222", "2222"),
            "789aa99988888888888888888888888888888777777766655554444332221110",
        ),
    ),
    (
        ("22222222222222222222222", "88877000000000000000000"),
        (
            concat!("2222222222", "2222222222", "2222222222", "2222222222", "2222222222", "2222222222", "2222"),
            "8887776666666666666666666666666666666666666666666666666666555554",
        ),
    ),
    (
        ("11111111111111111111111", "33455666777765443332211"),
        (
            concat!("1111111111", "1111111111", "1111111111", "1111111111", "1111111111", "1111111111", "1111"),
            "3345566677777777776666555555555544444433333222222222222222111111",
        ),
    ),
    (
        ("11111111111111111111111", "a9876543211000000000000"),
        (
            concat!("1111111111", "1111111111", "1111111111", "1111111111", "1111111111", "1111111111", "1111"),
            "a987665544332221766554433322211054433322221111003222111111111000",
        ),
    ),
    (
        ("01111111111111111111111", "a9765432211100000000000"),
        (
            concat!("01", "1111111111", "1111111111", "1111111111", "1111111111", "1111111111", "1111111111", "11"),
            "a987665544333222111111000000000000000000000000000000000000000000",
        ),
    ),
    (
        ("23011111111111111111111", "ba987654321111111111110"),
        (
            concat!("230", "1111111111", "1111111111", "1111111111", "1111111111", "1111111111", "1111111111", "1"),
            "ba98765432111111111111111111111111111111111111110000000000000000",
        ),
    ),
];

/// The `(duty, volume)` frame tables for SMB3 timbre `t` at note length `dur`.
fn smb3_table(t: u8, dur: f64) -> (&'static str, &'static str) {
    let (short, long) = &SMB3_TIMBRES[(t & 7) as usize];
    // The engine picks the short envelope for notes shorter than $13 frames.
    if dur * 60.0 < 19.0 { *short } else { *long }
}

/// A pulse wave shaped by an SMB3 timbre table: duty and volume change once
/// per 1/60 s frame, phase continuous like the hardware counter.
fn pulse_timbred(hz: f64, n: usize, sr: f64, duty_str: &str, vol_str: &str) -> Vec<f32> {
    let duty_bytes = duty_str.as_bytes();
    let vol_bytes = vol_str.as_bytes();
    let div = np::clip(np::round_even(CPU / (16.0 * hz.max(1e-6)) - 1.0), 8.0, 2047.0);
    let real = CPU / (16.0 * (div + 1.0));
    let mut cum = 0.0f64;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let frame = ((i as f64 / sr * 60.0) as usize).min(duty_bytes.len() - 1);
        let duty = (duty_bytes[frame] - b'0') as i32;
        let width = [1, 2, 4, 2][(duty & 3) as usize];
        let invert = duty & 3 == 3;
        cum += real;
        let step = ((cum / sr * 8.0).floor() as i64).rem_euclid(8);
        let mut on = step < width;
        if invert {
            on = !on;
        }
        let vol = (vol_bytes[frame] as char).to_digit(16).unwrap_or(0) as f32;
        out.push(if on { vol } else { 0.0 });
    }
    out
}

pub fn pulse(hz: f64, n: usize, duty: i32, sr: f64, bend: f64, bend_time: f64, vib_cents: f64) -> Vec<f32> {
    let width = [1, 2, 4, 2][(duty & 3) as usize];
    let invert = duty & 3 == 3;
    let mut cum = 0.0f64;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let f = if bend != 0.0 {
            let t = i as f64 / sr;
            hz * 2.0f64.powf(bend * (-t / bend_time).exp() / 12.0)
        } else {
            hz
        };
        let f = if vib_cents != 0.0 {
            let t = i as f64 / sr;
            let ramp = (t / 0.09).clamp(0.0, 1.0);
            f * 2.0f64.powf(vib_cents / 1200.0 * ramp * (2.0 * std::f64::consts::PI * 5.5 * t).sin())
        } else {
            f
        };
        let div = np::clip(np::round_even(CPU / (16.0 * f.max(1e-6)) - 1.0), 8.0, 2047.0);
        let real = CPU / (16.0 * (div + 1.0));
        cum += real;
        let step = ((cum / sr * 8.0).floor() as i64).rem_euclid(8);
        let mut on = step < width;
        if invert {
            on = !on;
        }
        out.push(if on { 15.0 } else { 0.0 });
    }
    out
}

pub fn triangle(hz: f64, n: usize, sr: f64) -> Vec<f32> {
    let t = timer(hz, 32.0);
    let real = CPU / (32.0 * (t as f64 + 1.0));
    (0..n)
        .map(|i| {
            let step = ((i as f64 / sr * real * 32.0).floor() as i64).rem_euclid(32);
            if step < 16 {
                (15 - step) as f32
            } else {
                (step - 16) as f32
            }
        })
        .collect()
}

pub fn noise(setting: i32, n: usize, sr: f64, mode: i32) -> Vec<f32> {
    let bits = noise_bits(mode);
    let rate = CPU / NOISE_PERIODS[setting.clamp(0, 15) as usize] as f64;
    let mul = f32c(15.0);
    (0..n)
        .map(|i| {
            let idx = ((i as f64 / sr * rate) as i64).rem_euclid(bits.len() as i64) as usize;
            bits[idx] * mul
        })
        .collect()
}

/// A sample as the DMC would play it back: seven bits, steps of two.
pub fn dpcm(y: &[f32], setting: i32, sr: u32) -> Vec<f32> {
    if y.is_empty() {
        return Vec::new();
    }
    let sr = sr as f64;
    let rate = CPU / DMC_PERIODS[setting.clamp(0, 15) as usize] as f64;
    let steps = ((y.len() as f64 / sr * rate) as usize).max(1);
    let xp: Vec<f64> = (0..y.len()).map(|i| i as f64 / sr).collect();
    let x: Vec<f64> = (0..steps).map(|i| i as f64 / rate).collect();
    let yd: Vec<f64> = y.iter().map(|v| *v as f64).collect();
    let want = np::interp(&x, &xp, &yd);
    let mut out = Vec::with_capacity(steps);
    let mut level = 64.0f64;
    for w in want {
        let w = np::clip(w * 63.0 + 64.0, 0.0, 127.0);
        level = if w > level { (level + 2.0).min(127.0) } else { (level - 2.0).max(0.0) };
        out.push(level as f32);
    }
    (0..y.len())
        .map(|i| {
            let k = ((i as f64 / sr * rate) as usize).min(steps - 1);
            out[k]
        })
        .collect()
}

/// `_down`: lowpass at 0.45 of the output rate and keep every 4th sample.
pub fn down(y: &[f32], sr: u32) -> Vec<f32> {
    let isr = (sr as usize * OVERSAMPLE) as f64;
    let lp = util::lowpass8_f32(y, 0.45 * sr as f64, isr, FftLen::Double);
    lp.iter().step_by(OVERSAMPLE).map(|v| *v as f32).collect()
}

pub fn mix_pulse(v: &[f32]) -> Vec<f32> {
    let (a, b, c) = (f32c(95.88), f32c(8128.0), f32c(100.0));
    let floor = f32c(1e-9);
    v.iter().map(|x| a / (b / x.max(floor) + c)).collect()
}

/// The triangle, noise and DMC share a curve. Evaluated in float64, as numpy
/// does once the 0-d `np.asarray(0.0)` arguments join the float32 one.
pub fn mix_tnd(tri: Option<&[f32]>, noi: Option<&[f32]>) -> Vec<f32> {
    let n = tri.map(|t| t.len()).or(noi.map(|t| t.len())).unwrap_or(0);
    (0..n)
        .map(|i| {
            let t = tri.map(|t| t[i] as f64).unwrap_or(0.0);
            let o = noi.map(|t| t[i] as f64).unwrap_or(0.0);
            let inner = t / 8227.0 + o / 12241.0 + 0.0 / 22638.0;
            (159.79 / (1.0 / inner.max(1e-12) + 100.0)) as f32
        })
        .collect()
}

pub fn floor_hz(voice: &Voice) -> f64 {
    if voice.base_hz != 0.0 || voice.kind == Kind::Noise {
        return 0.0;
    }
    CPU / ((if voice.kind == Kind::Triangle { 32.0 } else { 16.0 }) * 2048.0)
}

pub fn render_note(voice: &Voice, hz: f64, dur: f64, sr: u32, level: f64) -> Vec<f32> {
    let n = (util::py_round(dur * sr as f64).max(2)) as usize;
    let base = if voice.base_hz != 0.0 { voice.base_hz } else { hz };
    let hz = base * 2.0f64.powf(voice.transpose as f64 / 12.0);
    let isr = (sr as usize * OVERSAMPLE) as f64;
    let m = n * OVERSAMPLE;

    let raw = match voice.kind {
        Kind::Triangle => mix_tnd(Some(&triangle(hz, m, isr)), None),
        Kind::Noise => mix_tnd(None, Some(&noise(voice.setting, m, isr, voice.mode))),
        Kind::Pulse => match voice.smb3_timbre {
            Some(t) => {
                let (duty_str, vol_str) = smb3_table(t, dur);
                mix_pulse(&pulse_timbred(hz, m, isr, duty_str, vol_str))
            }
            None => mix_pulse(&pulse(hz, m, voice.duty, isr, voice.bend, voice.bend_time, voice.vib_cents)),
        },
    };
    let mut out = down(&raw, sr);
    let mean = np::mean_f32(&out);
    for o in &mut out {
        *o -= mean;
    }
    let peak = np::abs_max_f32(&out);
    if peak > 0.0 {
        let (p, a, g) = (peak, f32c(0.62), f32c(voice.gain));
        for o in &mut out {
            *o = *o / p * a * g;
        }
    }

    let sr_f = sr as f64;
    let edge = n.min((0.002 * sr_f) as usize);
    let vel = (util::py_round(level * 15.0).max(1)) as f64 / 15.0;
    let env_active = voice.env_time > 0.0 || voice.attack > 0.0;
    // float32 * float64 envelope promotes to float64 from here on. Voices
    // with neither decay nor envelope keep the exact float32 path (parity).
    if (voice.kind != Kind::Triangle && voice.decay > 0.0)
        || env_active
    {
        let mut wide: Vec<f64> = out.iter().map(|v| *v as f64).collect();
        if voice.decay > 0.0 {
            for (i, w) in wide.iter_mut().enumerate() {
                let t = i as f64 / sr_f;
                *w *= (1.0 - t / voice.decay).max(0.0).powf(1.5);
            }
        }
        if env_active {
            for (i, w) in wide.iter_mut().enumerate() {
                *w *= env_gain(voice, i as f64 / sr_f);
            }
        }
        for w in &mut wide {
            *w *= vel;
        }
        util::fade_tail_f64_by_f32(&mut wide, edge);
        return wide.iter().map(|v| *v as f32).collect();
    }
    if voice.kind != Kind::Triangle {
        // no decay or envelope: stays float32 and the velocity is a float32 scalar
        let vf = f32c(vel);
        for o in &mut out {
            *o *= vf;
        }
    }
    util::fade_tail_f32(&mut out, edge);
    out
}

/// Amplitude envelope for the expressive voices: an attack ramp, then a
/// settle from full level down to `sustain` over `env_time` (same curve
/// shape as the drum decays, but stopping at `sustain` instead of zero).
fn env_gain(voice: &Voice, t: f64) -> f64 {
    let mut g = 1.0f64;
    if voice.attack > 0.0 {
        g *= (t / voice.attack).clamp(0.0, 1.0);
    }
    if voice.env_time > 0.0 {
        let k = (1.0 - t / voice.env_time).max(0.0);
        g *= voice.sustain + (1.0 - voice.sustain) * k.powf(1.5);
    }
    g
}

pub fn voice_for(role: &str, program: Option<u8>) -> &'static Voice {
    let head = role.split(':').next().unwrap_or("");
    if head == "drums" {
        let group = role.split(':').next_back().unwrap_or("");
        let name = DRUMS.iter().find(|(g, _)| *g == group).map(|(_, n)| *n).unwrap_or("nes-perc");
        return voice(name).unwrap();
    }
    let by_role = match head {
        "bass" => Some("nes-bass"),
        "lead" => Some("nes-lead"),
        "chords" => Some("nes-chord"),
        "rhythm" => Some("nes-arp"),
        _ => None,
    };
    let name = by_role.or_else(|| {
        program.and_then(|p| match p {
            0..=31 => Some("nes-chord"),
            32..=39 => Some("nes-bass"),
            40..=87 => Some("nes-lead"),
            88..=95 => Some("nes-pad"),
            96..=103 => Some("nes-lead"),
            104..=127 => Some("nes-arp"),
            _ => None,
        })
    });
    voice(name.unwrap_or("pulse")).unwrap()
}

/// The voice `role` gets under `flavour` (e.g. "smb3"), or `None` when this
/// chip has no such flavour. Drums keep the standard NES kit.
pub fn voice_for_flavour(flavour: Option<&str>, role: &str, program: Option<u8>) -> Option<&'static Voice> {
    if flavour != Some("smb3") {
        return None;
    }
    let head = role.split(':').next().unwrap_or("");
    if head == "drums" {
        // SMB3's noise presets (spec: preset 2 snare, 1 hat, 3 cymbal wash);
        // kick stays the pitch-dropped pulse (SMB3's kick is a DMC sample).
        let group = role.split(':').next_back().unwrap_or("");
        let name = match group {
            "snare" => "smb3-snare",
            "hats" => "smb3-hat",
            "cymbals" => "smb3-cymbal",
            _ => return Some(voice_for(role, program)),
        };
        return voice(name);
    }
    let base = voice_for(role, program).name;
    let name = match base {
        "nes-bass" => "smb3-bass",
        "nes-chord" | "nes-pad" => "smb3-chord",
        "nes-arp" => "smb3-backup",
        _ => "smb3-lead",
    };
    voice(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms_at(buf: &[f32], sr: u32, from: f64, to: f64) -> f64 {
        let a = (from * sr as f64) as usize;
        let b = (to * sr as f64) as usize;
        let s: f64 = buf[a..b].iter().map(|v| (*v as f64).powi(2)).sum();
        (s / (b - a) as f64).sqrt()
    }

    #[test]
    fn expressive_voices_settle_below_their_attack() {
        for name in ["nes-lead", "nes-bass", "nes-chord", "nes-arp"] {
            let v = voice(name).unwrap();
            // Compare against the same voice with the envelope disabled:
            // vibrato/duty wobble moves raw RMS enough to mask the settle.
            let mut plain = v.clone();
            plain.sustain = 1.0;
            plain.env_time = 0.0;
            plain.attack = 0.0;
            let y = render_note(v, 440.0, 1.0, 44100, 0.9);
            let flat = render_note(&plain, 440.0, 1.0, 44100, 0.9);
            let late = rms_at(&y, 44100, 0.6, 0.9);
            let flat_late = rms_at(&flat, 44100, 0.6, 0.9);
            assert!(
                late < flat_late * 0.85,
                "{name}: settled {late} vs flat {flat_late}"
            );
        }
    }

    #[test]
    fn plain_pulse_stays_flat() {
        // The parity voice: constant level, no envelope, no vibrato.
        let v = voice("pulse").unwrap();
        let y = render_note(v, 440.0, 1.0, 44100, 0.9);
        let early = rms_at(&y, 44100, 0.05, 0.15);
        let late = rms_at(&y, 44100, 0.6, 0.9);
        assert!((late / early - 1.0).abs() < 0.05, "early {early} late {late}");
    }

    #[test]
    fn vibrato_actually_wobbles_the_pitch() {
        let v = voice("nes-lead").unwrap();
        let mut plain = v.clone();
        plain.vib_cents = 0.0;
        let a = render_note(v, 440.0, 0.5, 44100, 0.9);
        let b = render_note(&plain, 440.0, 0.5, 44100, 0.9);
        assert_eq!(a.len(), b.len());
        assert!(a.iter().zip(&b).any(|(x, y)| (x - y).abs() > 1e-4));
    }

    #[test]
    fn pad_swells_instead_of_attacking() {
        let v = voice("nes-pad").unwrap();
        let y = render_note(v, 440.0, 1.0, 44100, 0.9);
        let first = rms_at(&y, 44100, 0.0, 0.03);
        let settled = rms_at(&y, 44100, 0.4, 0.7);
        assert!(settled > first * 3.0, "first {first} settled {settled}");
    }

    #[test]
    fn chip_defaults_pick_expressive_voices() {
        assert_eq!(voice_for("lead", None).name, "nes-lead");
        assert_eq!(voice_for("bass", None).name, "nes-bass");
        assert_eq!(voice_for("chords", None).name, "nes-chord");
        assert_eq!(voice_for("rhythm", None).name, "nes-arp");
        assert_eq!(voice_for("drums:kick", None).name, "nes-kick");
        assert_eq!(voice_for("", Some(90)).name, "nes-pad");
        assert_eq!(voice_for("", Some(35)).name, "nes-bass");
        assert_eq!(voice_for("", Some(81)).name, "nes-lead");
    }

    #[test]
    fn smb3_flavour_maps_every_role() {
        assert_eq!(voice_for_flavour(Some("smb3"), "lead", None).unwrap().name, "smb3-lead");
        assert_eq!(voice_for_flavour(Some("smb3"), "bass", None).unwrap().name, "smb3-bass");
        assert_eq!(voice_for_flavour(Some("smb3"), "chords", None).unwrap().name, "smb3-chord");
        assert_eq!(voice_for_flavour(Some("smb3"), "rhythm", None).unwrap().name, "smb3-backup");
        assert_eq!(voice_for_flavour(Some("smb3"), "drums:kick", None).unwrap().name, "nes-kick");
        assert_eq!(voice_for_flavour(Some("smb3"), "drums:snare", None).unwrap().name, "smb3-snare");
        assert!(voice_for_flavour(Some("nope"), "lead", None).is_none());
        assert!(voice_for_flavour(None, "lead", None).is_none());
    }

    #[test]
    fn smb3_timbre_tables_are_well_formed() {
        for (short, long) in &SMB3_TIMBRES {
            for (duty, vol) in [short, long] {
                assert_eq!(duty.len(), vol.len(), "{duty} / {vol}");
                assert!(duty.bytes().all(|b| (b'0'..=b'3').contains(&b)), "{duty}");
                assert!(vol.bytes().all(|b| (b as char).is_ascii_hexdigit()), "{vol}");
            }
            assert_eq!(short.0.len(), 23, "short envelopes are $17 entries");
            assert_eq!(long.0.len(), 64, "long envelopes are $40 entries");
        }
    }

    #[test]
    fn smb3_lead_decays_like_the_game() {
        // Long timbre 1 reaches silence after ~38 frames (0.63 s).
        let v = voice("smb3-lead").unwrap();
        let y = render_note(v, 440.0, 1.0, 44100, 0.9);
        let early = rms_at(&y, 44100, 0.02, 0.1);
        let late = rms_at(&y, 44100, 0.75, 0.95);
        assert!(early > 0.01, "early {early}");
        assert!(late < early * 0.3, "early {early} late {late}");
    }
}
