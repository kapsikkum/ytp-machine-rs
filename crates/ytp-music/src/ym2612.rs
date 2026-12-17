//! The Mega Drive's YM2612 (port of `app/ytpmv/ym2612.py`): four-operator FM
//! modelled a whole note at a time, plus the 8-bit DAC channel and the
//! sampled noise drums.

use std::collections::HashMap;
use std::f64::consts::PI;
use std::sync::{Mutex, OnceLock};

use crate::gb::cdiv;
use crate::np::{self, C64};
use crate::util::{self, f32c, FftLen};

pub const MASTER_CLOCK: f64 = 53693175.0 / 7.0;
pub const FM_RATE: f64 = MASTER_CLOCK / 144.0;
pub const EG_RATE: f64 = FM_RATE / 3.0;
const AVG: [f64; 4] = [0.5, 0.625, 0.75, 0.875];
const DETUNE: [f64; 4] = [0.0, 3.4, 6.8, 10.2];
pub const LADDER_GAP: f64 = 0.003;
pub const DAC_RATE: f64 = 13300.0;

const CARRIERS: [&[usize]; 8] = [&[3], &[3], &[3], &[3], &[1, 3], &[1, 2, 3], &[1, 2, 3], &[0, 1, 2, 3]];

fn sin_table() -> &'static [i32; 256] {
    static T: OnceLock<[i32; 256]> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = [0i32; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let x = -(((i as f64 + 0.5) * PI / 512.0).sin().log2()) * 256.0;
            *v = np::round_even(x).min(4095.0) as i32;
        }
        t
    })
}

fn rate(r: i64, keycode: i64, ks: i64) -> i64 {
    if r <= 0 {
        0
    } else {
        (2 * r + (keycode >> (3 - ks))).min(63)
    }
}

fn per_tick(r: i64) -> f64 {
    if r <= 0 {
        0.0
    } else {
        (AVG[(r & 3) as usize] * 2.0f64.powi((r >> 2) as i32 - 11)).min(14.0)
    }
}

/// One operator. Rates are 0-31 (rr 0-15), levels are the chip's own.
#[derive(Clone, Copy, Debug)]
pub struct Op {
    pub mul: f64,
    pub dt: i64,
    pub tl: i64,
    pub ar: i64,
    pub d1r: i64,
    pub sl: i64,
    pub d2r: i64,
    pub rr: i64,
    pub ks: i64,
}

impl Default for Op {
    fn default() -> Self {
        Op { mul: 1.0, dt: 0, tl: 0, ar: 31, d1r: 0, sl: 0, d2r: 0, rr: 7, ks: 0 }
    }
}

impl Op {
    /// Attenuation over *ticks*, in the chip's units (0 loud, 1023 silent).
    pub fn envelope(&self, n: usize, keycode: i64, off: f64) -> Vec<f64> {
        let a = per_tick(rate(self.ar, keycode, self.ks)) / 16.0;
        let d1 = per_tick(rate(self.d1r, keycode, self.ks));
        let d2 = per_tick(rate(self.d2r, keycode, self.ks));
        let rr = per_tick(rate(self.rr * 2 + 1, keycode, self.ks));
        let sl = if self.sl >= 15 { 1023.0 } else { self.sl as f64 * 32.0 };

        let t_a = if a > 0.0 && a < 1.0 { (1.0f64 / 1024.0).ln() / (1.0 - a).ln() } else { 0.0 };
        let held = |t: f64| -> f64 {
            if a <= 0.0 {
                return 1023.0;
            }
            if t < t_a {
                return (1024.0 * (1.0 - a).powf(t) - 1.0).max(0.0);
            }
            let since = (t - t_a).max(0.0);
            let fall = sl.min(d1 * since);
            let later = if d1 > 0.0 { (since - sl / d1).max(0.0) } else { 0.0 };
            (fall + d2 * later).min(1023.0)
        };

        let last = if n > 0 { (n - 1) as f64 / 3.0 } else { 0.0 };
        let release = n > 0 && off < last;
        let at_off = if release { held(off) } else { 0.0 };
        let add = self.tl as f64 * 8.0;
        (0..n)
            .map(|i| {
                let t = i as f64 / 3.0;
                let e = if release && t >= off { (at_off + rr * (t - off)).min(1023.0) } else { held(t) };
                (e + add).min(1023.0)
            })
            .collect()
    }
}

#[derive(Clone, Debug)]
pub struct Patch {
    pub name: &'static str,
    pub about: &'static str,
    pub alg: usize,
    pub fb: i64,
    pub ops: [Op; 4],
    pub bend: f64,
    pub bend_time: f64,
    pub gain: f64,
    pub base_hz: f64,
    pub transpose: i32,
}

fn op(mul: f64, dt: i64, tl: i64, ar: i64, d1r: i64, sl: i64, d2r: i64, rr: i64, ks: i64) -> Op {
    Op { mul, dt, tl, ar, d1r, sl, d2r, rr, ks }
}

fn patch(name: &'static str, about: &'static str, alg: usize, fb: i64, gain: f64, ops: [Op; 4]) -> Patch {
    Patch { name, about, alg, fb, ops, bend: 0.0, bend_time: 0.008, gain, base_hz: 0.0, transpose: 0 }
}

pub fn patches() -> &'static [Patch] {
    static P: OnceLock<Vec<Patch>> = OnceLock::new();
    P.get_or_init(build_patches)
}

pub fn patch_by_name(name: &str) -> Option<&'static Patch> {
    patches().iter().find(|p| p.name == name)
}

fn build_patches() -> Vec<Patch> {
    let mut v = Vec::new();
    v.push(Patch {
        transpose: 12,
        ..patch(
            "bass",
            "slap bass, Sonic 2's own",
            0,
            1,
            0.9,
            [
                op(9.0, 0, 37, 31, 18, 2, 0, 15, 0),
                op(0.0, 7, 48, 31, 14, 2, 4, 15, 0),
                op(0.0, 3, 19, 31, 10, 2, 4, 15, 1),
                op(0.0, 0, 4, 31, 10, 2, 3, 15, 1),
            ],
        )
    });
    v.push(patch(
        "lead",
        "a hard synth lead",
        2,
        6,
        1.24,
        [
            op(1.0, 0, 22, 31, 10, 2, 3, 10, 1),
            op(2.0, 0, 34, 31, 14, 3, 4, 10, 2),
            op(1.0, 2, 28, 31, 12, 2, 3, 10, 1),
            op(1.0, 0, 8, 31, 8, 1, 2, 8, 1),
        ],
    ));
    v.push(patch(
        "organ",
        "drawbar organ, no FM at all",
        7,
        0,
        4.43,
        [
            op(1.0, 0, 10, 31, 0, 0, 0, 8, 0),
            op(2.0, 0, 16, 31, 0, 0, 0, 8, 0),
            op(4.0, 0, 24, 31, 0, 0, 0, 8, 1),
            op(8.0, 0, 34, 31, 0, 0, 0, 8, 2),
        ],
    ));
    v.push(patch(
        "brass",
        "synth brass, with the swell",
        2,
        5,
        1.48,
        [
            op(1.0, 0, 30, 24, 8, 2, 2, 8, 1),
            op(1.0, 0, 36, 22, 10, 3, 2, 8, 1),
            op(1.0, 1, 32, 26, 9, 2, 2, 8, 1),
            op(1.0, 0, 10, 28, 6, 1, 1, 8, 1),
        ],
    ));
    v.push(patch(
        "bell",
        "a struck bell, ringing on",
        5,
        2,
        3.95,
        [
            op(3.0, 0, 28, 31, 16, 6, 8, 10, 2),
            op(1.0, 0, 12, 31, 9, 8, 5, 6, 1),
            op(5.0, 0, 24, 31, 13, 9, 7, 6, 2),
            op(7.0, 0, 32, 31, 15, 10, 9, 6, 3),
        ],
    ));
    v.push(patch(
        "piano",
        "the electric piano everyone had",
        5,
        4,
        3.12,
        [
            op(14.0, 0, 36, 31, 26, 12, 18, 12, 3),
            op(1.0, 0, 12, 31, 12, 6, 6, 9, 2),
            op(1.0, 1, 18, 31, 13, 6, 6, 9, 2),
            op(2.0, 0, 30, 31, 18, 8, 9, 9, 2),
        ],
    ));
    v.push(patch(
        "strings",
        "a soft pad to sit behind things",
        4,
        2,
        2.28,
        [
            op(1.0, 0, 38, 18, 6, 2, 1, 5, 1),
            op(1.0, 0, 14, 20, 5, 1, 1, 4, 1),
            op(2.0, 0, 42, 17, 6, 2, 1, 5, 1),
            op(1.0, 1, 16, 19, 5, 1, 1, 4, 1),
        ],
    ));
    v.push(patch(
        "dist-guitar",
        "the distorted guitar: feedback all the way up, both pairs driven",
        4,
        7,
        1.0,
        [
            op(1.0, 0, 14, 31, 6, 3, 2, 9, 1),
            op(1.0, 1, 6, 31, 4, 2, 2, 9, 1),
            op(2.0, 5, 22, 31, 8, 4, 3, 9, 1),
            op(1.0, 2, 8, 31, 4, 2, 2, 9, 1),
        ],
    ));
    v.push(patch(
        "clean-guitar",
        "a plucked guitar: a bright attack that dies back to the note",
        4,
        3,
        2.0,
        [
            op(3.0, 0, 26, 31, 20, 10, 10, 10, 2),
            op(1.0, 0, 6, 31, 9, 5, 6, 9, 1),
            op(1.0, 1, 30, 31, 16, 8, 8, 10, 2),
            op(2.0, 0, 16, 31, 11, 6, 7, 9, 1),
        ],
    ));
    v.push(Patch {
        transpose: 12,
        ..patch(
            "synth-bass",
            "a synth bass: fat, buzzy and held",
            4,
            5,
            1.3,
            [
                op(1.0, 0, 18, 31, 10, 5, 2, 12, 0),
                op(1.0, 0, 4, 31, 6, 2, 1, 12, 0),
                op(1.0, 1, 28, 31, 14, 8, 3, 12, 0),
                op(0.5, 0, 10, 31, 6, 2, 1, 12, 0),
            ],
        )
    });
    v.push(patch(
        "sor2-bass",
        "Streets of Rage 2 · Go Straight — Yuzo Koshiro punchy 90s house slap/sub FM bass",
        4,
        3,
        1.15,
        [
            op(2.0, 0, 20, 31, 18, 8, 3, 12, 0),
            op(1.0, 0, 4, 31, 9, 4, 2, 12, 0),
            op(7.0, 1, 24, 31, 25, 15, 0, 14, 0),
            op(1.0, 0, 10, 31, 20, 12, 4, 12, 0),
        ],
    ));
    v.push(patch(
        "s3k-ice-bass",
        "Sonic 3 · Ice Cap — deep warm funky synth FM bass",
        5,
        4,
        1.25,
        [
            op(1.0, 0, 18, 31, 12, 6, 2, 11, 0),
            op(1.0, 0, 6, 31, 7, 3, 1, 11, 0),
            op(1.0, 2, 8, 31, 7, 3, 1, 11, 0),
            op(2.0, 6, 22, 31, 11, 5, 2, 11, 0),
        ],
    ));
    v.push(patch(
        "tf4-bass",
        "Thunder Force IV · Metal Squad — gritty overdriven rock/metal FM pick bass",
        0,
        7,
        0.95,
        [
            op(5.0, 1, 28, 31, 22, 10, 4, 13, 0),
            op(2.0, 0, 22, 31, 15, 7, 3, 12, 0),
            op(1.0, 2, 18, 31, 12, 5, 2, 12, 0),
            op(1.0, 0, 4, 31, 9, 4, 2, 12, 0),
        ],
    ));
    v.push(patch(
        "cvb-bass",
        "Castlevania: Bloodlines · Iron Blue — heavy dark gothic octave FM bass",
        4,
        5,
        1.1,
        [
            op(1.0, 0, 16, 31, 10, 5, 2, 10, 0),
            op(0.0, 0, 6, 31, 8, 3, 2, 10, 0),
            op(3.0, 1, 22, 31, 14, 7, 3, 10, 0),
            op(1.0, 1, 10, 31, 10, 4, 2, 10, 0),
        ],
    ));
    v.push(patch(
        "s1-green-bass",
        "Sonic 1 · Green Hill — bouncy woody slap FM bass",
        2,
        2,
        1.05,
        [
            op(6.0, 0, 26, 31, 26, 15, 0, 14, 0),
            op(2.0, 1, 32, 31, 18, 9, 3, 13, 0),
            op(1.0, 0, 18, 31, 14, 6, 3, 13, 0),
            op(1.0, 0, 4, 31, 15, 10, 4, 13, 0),
        ],
    ));
    v.push(patch(
        "outrun-bass",
        "OutRun · Magical Sound — driving bright arcade synth-pop FM bass",
        3,
        5,
        1.2,
        [
            op(4.0, 0, 24, 31, 20, 9, 3, 12, 0),
            op(2.0, 1, 22, 31, 16, 7, 2, 12, 0),
            op(1.0, 3, 20, 31, 12, 5, 2, 12, 0),
            op(1.0, 0, 4, 31, 11, 5, 2, 12, 0),
        ],
    ));
    v.push(patch(
        "square-lead",
        "a square lead: odd harmonics only, like the handhelds",
        4,
        0,
        1.0,
        [
            op(2.0, 0, 34, 31, 0, 0, 0, 9, 0),
            op(1.0, 0, 6, 31, 2, 1, 1, 9, 0),
            op(2.0, 1, 36, 31, 0, 0, 0, 9, 0),
            op(1.0, 1, 10, 31, 2, 1, 1, 9, 0),
        ],
    ));
    v.push(patch(
        "reed",
        "a reed: sax, clarinet, harmonica, with the buzz up front",
        2,
        4,
        1.0,
        [
            op(3.0, 0, 34, 26, 8, 4, 2, 9, 1),
            op(1.0, 0, 28, 25, 6, 3, 1, 9, 1),
            op(2.0, 0, 32, 26, 7, 3, 1, 9, 1),
            op(1.0, 0, 8, 24, 4, 1, 1, 9, 1),
        ],
    ));
    v.push(patch(
        "flute",
        "a flute or whistle: nearly a sine, breathed into",
        4,
        6,
        1.6,
        [
            op(4.0, 0, 56, 26, 10, 6, 4, 8, 1),
            op(1.0, 0, 8, 22, 2, 1, 1, 8, 1),
            op(1.0, 0, 44, 24, 4, 2, 1, 8, 1),
            op(2.0, 0, 34, 22, 2, 1, 1, 8, 1),
        ],
    ));
    v.push(patch(
        "marimba",
        "mallets: a woody knock gone in a moment",
        4,
        0,
        2.4,
        [
            op(4.0, 0, 30, 31, 24, 15, 0, 12, 2),
            op(1.0, 0, 4, 31, 15, 10, 12, 10, 2),
            op(10.0, 0, 40, 31, 28, 15, 0, 12, 2),
            op(3.0, 0, 26, 31, 20, 12, 14, 10, 2),
        ],
    ));
    v.push(patch(
        "choir",
        "voices: a slow, hollow aah",
        4,
        1,
        1.3,
        [
            op(2.0, 0, 40, 16, 3, 2, 1, 6, 1),
            op(1.0, 0, 10, 15, 2, 1, 1, 5, 1),
            op(3.0, 2, 46, 16, 3, 2, 1, 6, 1),
            op(1.0, 6, 12, 15, 2, 1, 1, 5, 1),
        ],
    ));
    v.push(patch(
        "stab",
        "an orchestra hit: everything at once, then gone",
        5,
        6,
        2.2,
        [
            op(1.0, 0, 16, 31, 14, 8, 10, 12, 1),
            op(1.0, 0, 6, 31, 12, 8, 12, 12, 1),
            op(2.0, 1, 10, 31, 12, 8, 12, 12, 1),
            op(3.0, 5, 14, 31, 13, 9, 12, 12, 1),
        ],
    ));
    v.push(Patch {
        base_hz: 54.0,
        bend: 30.0,
        bend_time: 0.012,
        ..patch(
            "md-kick",
            "a sine dropped hard, the FM kick",
            0,
            0,
            0.77,
            [
                op(1.0, 0, 40, 31, 26, 4, 20, 12, 0),
                op(1.0, 0, 64, 31, 31, 15, 31, 15, 0),
                op(1.0, 0, 64, 31, 31, 15, 31, 15, 0),
                op(1.0, 0, 2, 31, 18, 15, 0, 10, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 196.0,
        ..patch(
            "md-snare",
            "a snare sample off the DAC, as Sonic played its drums",
            4,
            7,
            1.9,
            [
                op(15.0, 0, 22, 31, 24, 15, 0, 12, 0),
                op(14.0, 0, 10, 31, 17, 15, 0, 12, 0),
                op(11.0, 0, 26, 31, 26, 15, 0, 12, 0),
                op(13.0, 0, 14, 31, 17, 15, 0, 12, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 880.0,
        ..patch(
            "md-hat",
            "a hi-hat sample off the DAC, over almost before it starts",
            4,
            7,
            3.03,
            [
                op(15.0, 0, 20, 31, 24, 15, 0, 15, 0),
                op(13.0, 0, 16, 31, 20, 15, 0, 15, 0),
                op(14.0, 0, 24, 31, 24, 15, 0, 15, 0),
                op(15.0, 0, 18, 31, 20, 15, 0, 15, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 130.0,
        bend: 14.0,
        bend_time: 0.03,
        ..patch(
            "md-tom",
            "a kick with less of a drop, and tuned",
            0,
            1,
            1.06,
            [
                op(2.0, 0, 38, 31, 22, 5, 14, 12, 0),
                op(1.0, 0, 60, 31, 28, 15, 31, 15, 0),
                op(1.0, 0, 44, 31, 20, 6, 12, 12, 0),
                op(1.0, 0, 6, 31, 16, 15, 0, 10, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 1100.0,
        ..patch(
            "md-cymbal",
            "a cymbal sample off the DAC, left to ring",
            4,
            7,
            2.43,
            [
                op(15.0, 0, 24, 31, 16, 15, 0, 6, 0),
                op(14.0, 0, 14, 31, 13, 15, 0, 5, 0),
                op(13.0, 0, 28, 31, 16, 15, 0, 6, 0),
                op(11.0, 0, 18, 31, 13, 15, 0, 5, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 420.0,
        ..patch(
            "md-perc",
            "a tick and nothing after it",
            4,
            6,
            2.79,
            [
                op(15.0, 0, 26, 31, 24, 15, 0, 15, 0),
                op(9.0, 0, 16, 31, 20, 15, 0, 15, 0),
                op(12.0, 0, 30, 31, 24, 15, 0, 15, 0),
                op(7.0, 0, 20, 31, 20, 15, 0, 15, 0),
            ],
        )
    });

    // ── Sonic the Hedgehog 2 ─────────────────────────────────────────────────
    v.push(Patch {
        base_hz: 58.0,
        bend: 34.0,
        bend_time: 0.009,
        ..patch(
            "s2-kick",
            "Sonic 2: tight FM kick with a punchy transient click",
            0,
            2,
            0.88,
            [
                op(3.0, 0, 34, 31, 28, 15, 0, 14, 0),
                op(1.0, 0, 44, 31, 26, 8, 22, 14, 0),
                op(1.0, 0, 28, 31, 24, 12, 24, 14, 0),
                op(1.0, 0, 2, 31, 19, 15, 0, 12, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 210.0,
        ..patch(
            "s2-snare",
            "Sonic 2: crunchy 8.3 kHz DAC snare with tight chest snap",
            4,
            7,
            1.9,
            [
                op(15.0, 0, 22, 31, 24, 15, 0, 12, 0),
                op(14.0, 0, 10, 31, 17, 15, 0, 12, 0),
                op(11.0, 0, 26, 31, 26, 15, 0, 12, 0),
                op(13.0, 0, 14, 31, 17, 15, 0, 12, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 920.0,
        ..patch(
            "s2-hat",
            "Sonic 2: gritty 8.3 kHz DAC closed hi-hat, crisp and dry",
            4,
            7,
            2.9,
            [
                op(15.0, 0, 20, 31, 25, 15, 0, 15, 0),
                op(13.0, 0, 16, 31, 21, 15, 0, 15, 0),
                op(14.0, 0, 24, 31, 25, 15, 0, 15, 0),
                op(15.0, 0, 18, 31, 21, 15, 0, 15, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 155.0,
        bend: 18.0,
        bend_time: 0.024,
        ..patch(
            "s2-tom",
            "Sonic 2: snappy FM tom with bright Casino Night ring",
            1,
            3,
            1.15,
            [
                op(3.0, 1, 30, 31, 24, 10, 16, 12, 0),
                op(1.0, 0, 36, 31, 22, 8, 18, 12, 0),
                op(2.0, 2, 32, 31, 20, 6, 14, 12, 0),
                op(1.0, 0, 4, 31, 17, 15, 0, 11, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 1150.0,
        ..patch(
            "s2-cymbal",
            "Sonic 2: crunchy 8.3 kHz DAC crash cymbal with metallic shimmer",
            4,
            7,
            2.4,
            [
                op(15.0, 0, 24, 31, 16, 15, 0, 6, 0),
                op(14.0, 0, 14, 31, 13, 15, 0, 5, 0),
                op(13.0, 0, 28, 31, 16, 15, 0, 6, 0),
                op(11.0, 0, 18, 31, 13, 15, 0, 5, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 520.0,
        bend: 4.0,
        bend_time: 0.008,
        ..patch(
            "s2-perc",
            "Sonic 2: bright FM woodblock and synth-clave tick",
            4,
            3,
            2.35,
            [
                op(7.0, 1, 24, 31, 26, 15, 0, 15, 0),
                op(3.0, 0, 10, 31, 22, 15, 0, 14, 0),
                op(11.0, 2, 28, 31, 26, 15, 0, 15, 0),
                op(5.0, 0, 14, 31, 22, 15, 0, 14, 0),
            ],
        )
    });

    // ── Sonic 3 & Knuckles ───────────────────────────────────────────────────
    v.push(Patch {
        base_hz: 52.0,
        ..patch(
            "s3k-kick",
            "Sonic 3 & Knuckles: heavy 11 kHz DAC go-go sub kick",
            0,
            0,
            0.9,
            [
                op(1.0, 0, 40, 31, 26, 4, 20, 12, 0),
                op(1.0, 0, 64, 31, 31, 15, 31, 15, 0),
                op(1.0, 0, 64, 31, 31, 15, 31, 15, 0),
                op(1.0, 0, 2, 31, 18, 15, 0, 10, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 225.0,
        ..patch(
            "s3k-snare",
            "Sonic 3 & Knuckles: New Jack Swing 11 kHz gated DAC snare",
            4,
            7,
            1.95,
            [
                op(15.0, 0, 22, 31, 24, 15, 0, 12, 0),
                op(14.0, 0, 10, 31, 17, 15, 0, 12, 0),
                op(11.0, 0, 26, 31, 26, 15, 0, 12, 0),
                op(13.0, 0, 14, 31, 17, 15, 0, 12, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 980.0,
        ..patch(
            "s3k-hat",
            "Sonic 3 & Knuckles: tight hip-hop 11 kHz DAC closed hi-hat",
            4,
            7,
            2.95,
            [
                op(15.0, 0, 20, 31, 24, 15, 0, 15, 0),
                op(13.0, 0, 16, 31, 20, 15, 0, 15, 0),
                op(14.0, 0, 24, 31, 24, 15, 0, 15, 0),
                op(15.0, 0, 18, 31, 20, 15, 0, 15, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 120.0,
        bend: 20.0,
        bend_time: 0.032,
        ..patch(
            "s3k-tom",
            "Sonic 3 & Knuckles: deep Ice Cap resonant FM floor tom",
            0,
            2,
            1.12,
            [
                op(2.0, 0, 32, 31, 21, 5, 14, 12, 0),
                op(1.0, 1, 48, 31, 24, 10, 20, 12, 0),
                op(1.0, 0, 36, 31, 19, 6, 12, 12, 0),
                op(1.0, 0, 4, 31, 15, 15, 0, 10, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 1220.0,
        ..patch(
            "s3k-cymbal",
            "Sonic 3 & Knuckles: bright 11 kHz DAC splash crash cymbal",
            4,
            7,
            2.45,
            [
                op(15.0, 0, 24, 31, 16, 15, 0, 6, 0),
                op(14.0, 0, 14, 31, 13, 15, 0, 5, 0),
                op(13.0, 0, 28, 31, 16, 15, 0, 6, 0),
                op(11.0, 0, 18, 31, 13, 15, 0, 5, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 460.0,
        ..patch(
            "s3k-perc",
            "Sonic 3 & Knuckles: Flying Battery 11 kHz DAC clap-rim burst",
            4,
            6,
            2.5,
            [
                op(15.0, 0, 26, 31, 24, 15, 0, 15, 0),
                op(9.0, 0, 16, 31, 20, 15, 0, 15, 0),
                op(12.0, 0, 30, 31, 24, 15, 0, 15, 0),
                op(7.0, 0, 20, 31, 20, 15, 0, 15, 0),
            ],
        )
    });

    // ── Streets of Rage 2 ────────────────────────────────────────────────────
    v.push(Patch {
        base_hz: 50.0,
        ..patch(
            "sor2-kick",
            "Streets of Rage 2: Yuzo Koshiro 13.8 kHz club DAC sub kick",
            0,
            0,
            0.95,
            [
                op(1.0, 0, 40, 31, 26, 4, 20, 12, 0),
                op(1.0, 0, 64, 31, 31, 15, 31, 15, 0),
                op(1.0, 0, 64, 31, 31, 15, 31, 15, 0),
                op(1.0, 0, 2, 31, 18, 15, 0, 10, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 205.0,
        ..patch(
            "sor2-snare",
            "Streets of Rage 2: crisp 13.8 kHz house DAC snare-clap",
            4,
            7,
            2.0,
            [
                op(15.0, 0, 22, 31, 24, 15, 0, 12, 0),
                op(14.0, 0, 10, 31, 17, 15, 0, 12, 0),
                op(11.0, 0, 26, 31, 26, 15, 0, 12, 0),
                op(13.0, 0, 14, 31, 17, 15, 0, 12, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 1050.0,
        ..patch(
            "sor2-hat",
            "Streets of Rage 2: razor-sharp 13.8 kHz techno DAC hi-hat",
            4,
            7,
            3.0,
            [
                op(15.0, 0, 20, 31, 24, 15, 0, 15, 0),
                op(13.0, 0, 16, 31, 20, 15, 0, 15, 0),
                op(14.0, 0, 24, 31, 24, 15, 0, 15, 0),
                op(15.0, 0, 18, 31, 20, 15, 0, 15, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 142.0,
        bend: 16.0,
        bend_time: 0.028,
        ..patch(
            "sor2-tom",
            "Streets of Rage 2: punchy FM club synth tom",
            2,
            4,
            1.22,
            [
                op(1.0, 0, 26, 31, 22, 7, 15, 12, 0),
                op(2.0, 1, 34, 31, 24, 10, 16, 12, 0),
                op(1.0, 2, 28, 31, 20, 6, 14, 12, 0),
                op(1.0, 0, 5, 31, 16, 15, 0, 11, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 1300.0,
        ..patch(
            "sor2-cymbal",
            "Streets of Rage 2: shimmering 13.8 kHz techno ride-crash DAC",
            4,
            7,
            2.45,
            [
                op(15.0, 0, 24, 31, 16, 15, 0, 6, 0),
                op(14.0, 0, 14, 31, 13, 15, 0, 5, 0),
                op(13.0, 0, 28, 31, 16, 15, 0, 6, 0),
                op(11.0, 0, 18, 31, 13, 15, 0, 5, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 640.0,
        bend: 0.0,
        bend_time: 0.008,
        ..patch(
            "sor2-perc",
            "Streets of Rage 2: metallic FM 808-style cowbell",
            4,
            1,
            2.1,
            [
                op(5.0, 3, 22, 31, 20, 8, 14, 13, 0),
                op(1.0, 0, 8, 31, 17, 6, 14, 12, 0),
                op(7.0, 6, 26, 31, 22, 9, 15, 13, 0),
                op(1.5, 2, 12, 31, 18, 7, 14, 12, 0),
            ],
        )
    });

    // ── Thunder Force IV ─────────────────────────────────────────────────────
    v.push(Patch {
        base_hz: 62.0,
        ..patch(
            "tf4-kick",
            "Thunder Force IV: clicky 15.6 kHz metal double-bass DAC kick",
            0,
            0,
            0.92,
            [
                op(1.0, 0, 40, 31, 26, 4, 20, 12, 0),
                op(1.0, 0, 64, 31, 31, 15, 31, 15, 0),
                op(1.0, 0, 64, 31, 31, 15, 31, 15, 0),
                op(1.0, 0, 2, 31, 18, 15, 0, 10, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 240.0,
        ..patch(
            "tf4-snare",
            "Thunder Force IV: massive 15.6 kHz gated stadium metal DAC snare",
            4,
            7,
            2.05,
            [
                op(15.0, 0, 22, 31, 24, 15, 0, 12, 0),
                op(14.0, 0, 10, 31, 17, 15, 0, 12, 0),
                op(11.0, 0, 26, 31, 26, 15, 0, 12, 0),
                op(13.0, 0, 14, 31, 17, 15, 0, 12, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 1120.0,
        ..patch(
            "tf4-hat",
            "Thunder Force IV: aggressive bright 15.6 kHz metal DAC hi-hat",
            4,
            7,
            3.05,
            [
                op(15.0, 0, 20, 31, 24, 15, 0, 15, 0),
                op(13.0, 0, 16, 31, 20, 15, 0, 15, 0),
                op(14.0, 0, 24, 31, 24, 15, 0, 15, 0),
                op(15.0, 0, 18, 31, 20, 15, 0, 15, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 175.0,
        bend: 24.0,
        bend_time: 0.022,
        ..patch(
            "tf4-tom",
            "Thunder Force IV: screaming hard-rock FM rack tom",
            3,
            5,
            1.28,
            [
                op(4.0, 2, 24, 31, 25, 11, 16, 13, 0),
                op(1.0, 0, 28, 31, 20, 7, 14, 12, 0),
                op(2.0, 3, 24, 31, 22, 9, 15, 12, 0),
                op(1.0, 0, 4, 31, 16, 15, 0, 11, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 1400.0,
        ..patch(
            "tf4-cymbal",
            "Thunder Force IV: bright 15.6 kHz metal china-crash DAC cymbal",
            4,
            7,
            2.5,
            [
                op(15.0, 0, 24, 31, 16, 15, 0, 6, 0),
                op(14.0, 0, 14, 31, 13, 15, 0, 5, 0),
                op(13.0, 0, 28, 31, 16, 15, 0, 6, 0),
                op(11.0, 0, 18, 31, 13, 15, 0, 5, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 780.0,
        bend: 7.0,
        bend_time: 0.006,
        ..patch(
            "tf4-perc",
            "Thunder Force IV: high-energy FM metal bell and rim ping",
            5,
            4,
            2.65,
            [
                op(7.0, 2, 20, 31, 24, 10, 16, 14, 0),
                op(2.0, 0, 12, 31, 21, 15, 0, 14, 0),
                op(5.0, 3, 18, 31, 23, 15, 0, 14, 0),
                op(11.0, 5, 22, 31, 25, 15, 0, 14, 0),
            ],
        )
    });

    // ── Castlevania: Bloodlines ──────────────────────────────────────────────
    v.push(Patch {
        base_hz: 48.0,
        bend: 26.0,
        bend_time: 0.016,
        ..patch(
            "cvb-kick",
            "Castlevania: Bloodlines: heavy gothic FM kick with woody weight",
            0,
            3,
            0.92,
            [
                op(2.0, 1, 32, 31, 24, 6, 18, 12, 0),
                op(1.0, 0, 42, 31, 24, 8, 20, 12, 0),
                op(1.0, 0, 36, 31, 22, 10, 18, 12, 0),
                op(1.0, 0, 3, 31, 16, 15, 0, 10, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 185.0,
        ..patch(
            "cvb-snare",
            "Castlevania: Bloodlines: cavernous 12 kHz gothic hall DAC snare",
            4,
            7,
            1.9,
            [
                op(15.0, 0, 22, 31, 24, 15, 0, 12, 0),
                op(14.0, 0, 10, 31, 17, 15, 0, 12, 0),
                op(11.0, 0, 26, 31, 26, 15, 0, 12, 0),
                op(13.0, 0, 14, 31, 17, 15, 0, 12, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 840.0,
        ..patch(
            "cvb-hat",
            "Castlevania: Bloodlines: dark crisp 12 kHz DAC hi-hat",
            4,
            7,
            2.85,
            [
                op(15.0, 0, 20, 31, 24, 15, 0, 15, 0),
                op(13.0, 0, 16, 31, 20, 15, 0, 15, 0),
                op(14.0, 0, 24, 31, 24, 15, 0, 15, 0),
                op(15.0, 0, 18, 31, 20, 15, 0, 15, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 105.0,
        bend: 12.0,
        bend_time: 0.04,
        ..patch(
            "cvb-tom",
            "Castlevania: Bloodlines: booming timpani-like gothic FM tom",
            1,
            4,
            1.18,
            [
                op(1.0, 0, 28, 31, 18, 4, 10, 9, 0),
                op(2.0, 2, 34, 31, 20, 6, 12, 9, 0),
                op(1.0, 1, 30, 31, 16, 5, 10, 9, 0),
                op(1.0, 0, 4, 31, 13, 12, 8, 8, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 1020.0,
        ..patch(
            "cvb-cymbal",
            "Castlevania: Bloodlines: dark 12 kHz gothic gong-crash DAC",
            4,
            7,
            2.38,
            [
                op(15.0, 0, 24, 31, 16, 15, 0, 6, 0),
                op(14.0, 0, 14, 31, 13, 15, 0, 5, 0),
                op(13.0, 0, 28, 31, 16, 15, 0, 6, 0),
                op(11.0, 0, 18, 31, 13, 15, 0, 5, 0),
            ],
        )
    });
    v.push(Patch {
        base_hz: 360.0,
        bend: 2.0,
        bend_time: 0.01,
        ..patch(
            "cvb-perc",
            "Castlevania: Bloodlines: dry baroque FM woodblock-castanet",
            4,
            2,
            2.25,
            [
                op(6.0, 1, 24, 31, 27, 15, 0, 15, 0),
                op(2.0, 0, 8, 31, 23, 15, 0, 15, 0),
                op(9.0, 3, 28, 31, 26, 15, 0, 15, 0),
                op(4.0, 0, 12, 31, 23, 15, 0, 15, 0),
            ],
        )
    });

    // ── Sonic 2 flavour melodic patches: voices 0/2/3/7 decoded from the
    // Emerald Hill Zone bank in s2disasm (sound/music/82 - EHZ.asm), in the
    // order its FM tracks use them (3 = main melody, 7 = bass, 2 = stabs,
    // 0 = additive sparkle). Drum kits for this game are above.
    v.push(patch(
        "s2-lead",
        "Sonic 2 (Emerald Hill) lead voice, as ripped",
        5,
        7,
        1.3,
        [
            op(1.0, 0, 0, 15, 5, 1, 0, 11, 0),
            op(1.0, 5, 0, 20, 5, 2, 0, 11, 0),
            op(1.0, 2, 0, 20, 5, 2, 0, 11, 0),
            op(1.0, 0, 25, 18, 10, 2, 0, 11, 0),
        ],
    ));
    v.push(patch(
        "s2-bass",
        "Sonic 2 (Emerald Hill) bass voice, as ripped",
        0,
        1,
        3.0,
        [
            op(0.0, 0, 0, 31, 10, 2, 3, 15, 1),
            op(0.0, 3, 19, 31, 10, 2, 4, 15, 1),
            op(0.0, 7, 45, 31, 14, 2, 4, 15, 0),
            op(10.0, 0, 36, 31, 18, 2, 0, 15, 0),
        ],
    ));
    v.push(patch(
        "s2-chord",
        "Sonic 2 (Emerald Hill) stab voice, as ripped",
        5,
        7,
        1.4,
        [
            op(2.0, 0, 4, 14, 10, 1, 14, 15, 0),
            op(1.0, 0, 4, 12, 7, 1, 14, 15, 2),
            op(2.0, 0, 4, 14, 10, 1, 0, 15, 0),
            op(2.0, 0, 26, 20, 8, 1, 0, 15, 0),
        ],
    ));
    v.push(patch(
        "s2-arp",
        "Sonic 2 (Emerald Hill) additive sparkle voice, as ripped",
        7,
        0,
        1.0,
        [
            op(2.0, 0, 0, 31, 14, 5, 2, 4, 0),
            op(1.0, 0, 0, 31, 14, 5, 2, 5, 0),
            op(0.0, 0, 0, 31, 14, 5, 2, 5, 0),
            op(5.0, 0, 0, 31, 14, 5, 2, 5, 0),
        ],
    ));

    // ── Sonic 3 & Knuckles flavour melodic patches: voices decoded from
    // the game's Universal Voice Bank (skdisasm, Sound/Z80 Sound Driver.asm)
    // — 0x20 "Nice Synth like lead", 0x15 "Picked Bass" (Angel Island's bass
    // line alternates it with 0x14), 0x18 "Pipe Organ", 0x11 "Synth Brass 2".
    v.push(patch(
        "s3k-lead",
        "Sonic 3 & Knuckles: Nice Synth like lead, as ripped",
        6,
        7,
        1.3,
        [
            op(1.0, 3, 15, 31, 0, 0, 0, 10, 0),
            op(2.0, 3, 15, 31, 0, 0, 0, 10, 0),
            op(1.0, 7, 15, 31, 6, 0, 6, 10, 0),
            op(7.0, 7, 27, 31, 13, 1, 8, 5, 0),
        ],
    ));
    v.push(patch(
        "s3k-bass",
        "Sonic 3 & Knuckles: Picked Bass, as ripped",
        0,
        5,
        1.0,
        [
            op(1.0, 0, 0, 31, 5, 3, 5, 15, 0),
            op(0.0, 3, 30, 29, 6, 2, 2, 15, 0),
            op(0.0, 0, 20, 31, 19, 4, 3, 15, 0),
            op(1.0, 7, 14, 31, 19, 4, 3, 15, 0),
        ],
    ));
    v.push(patch(
        "s3k-chord",
        "Sonic 3 & Knuckles: Pipe Organ, as ripped",
        7,
        0,
        1.2,
        [
            op(1.0, 7, 0, 31, 3, 2, 0, 15, 0),
            op(2.0, 3, 0, 31, 5, 2, 0, 15, 0),
            op(4.0, 7, 10, 31, 10, 3, 0, 15, 0),
            op(4.0, 3, 10, 31, 10, 3, 0, 15, 0),
        ],
    ));
    v.push(patch(
        "s3k-rhythm",
        "Sonic 3 & Knuckles: Synth Brass 2, as ripped",
        5,
        7,
        1.3,
        [
            op(2.0, 0, 0, 20, 10, 10, 5, 15, 0),
            op(1.0, 0, 2, 31, 2, 2, 5, 15, 0),
            op(0.0, 0, 0, 31, 2, 2, 5, 15, 0),
            op(1.0, 0, 28, 18, 7, 2, 5, 15, 0),
        ],
    ));
    v
}

pub const DRUMS: &[(&str, &str)] = &[
    ("kick", "md-kick"),
    ("snare", "md-snare"),
    ("hats", "md-hat"),
    ("toms", "md-tom"),
    ("cymbals", "md-cymbal"),
    ("perc", "md-perc"),
    ("kick", "s2-kick"),
    ("snare", "s2-snare"),
    ("hats", "s2-hat"),
    ("toms", "s2-tom"),
    ("cymbals", "s2-cymbal"),
    ("perc", "s2-perc"),
    ("kick", "s3k-kick"),
    ("snare", "s3k-snare"),
    ("hats", "s3k-hat"),
    ("toms", "s3k-tom"),
    ("cymbals", "s3k-cymbal"),
    ("perc", "s3k-perc"),
    ("kick", "sor2-kick"),
    ("snare", "sor2-snare"),
    ("hats", "sor2-hat"),
    ("toms", "sor2-tom"),
    ("cymbals", "sor2-cymbal"),
    ("perc", "sor2-perc"),
    ("kick", "tf4-kick"),
    ("snare", "tf4-snare"),
    ("hats", "tf4-hat"),
    ("toms", "tf4-tom"),
    ("cymbals", "tf4-cymbal"),
    ("perc", "tf4-perc"),
    ("kick", "cvb-kick"),
    ("snare", "cvb-snare"),
    ("hats", "cvb-hat"),
    ("toms", "cvb-tom"),
    ("cymbals", "cvb-cymbal"),
    ("perc", "cvb-perc"),
];

pub const SAMPLED_DRUMS: &[&str] = &[
    "md-snare",
    "md-hat",
    "md-cymbal",
    "s2-snare",
    "s2-hat",
    "s2-cymbal",
    "s3k-kick",
    "s3k-snare",
    "s3k-hat",
    "s3k-cymbal",
    "s3k-perc",
    "sor2-kick",
    "sor2-snare",
    "sor2-hat",
    "sor2-cymbal",
    "tf4-kick",
    "tf4-snare",
    "tf4-hat",
    "tf4-cymbal",
    "cvb-snare",
    "cvb-hat",
    "cvb-cymbal",
];

/// Four whole cycles of phase is the chip's deepest modulation. 14-bit signed output.
fn fm_op(phase: &[f64], env: &[f64], modulator: Option<&[f64]>) -> Vec<f64> {
    let sin = sin_table();
    (0..phase.len())
        .map(|i| {
            let mut idx = (phase[i] * 1024.0).floor() as i64;
            if let Some(m) = modulator {
                idx += (m[i] * 0.5) as i64;
            }
            idx &= 0x3FF;
            let quarter = (idx & 0xFF) as usize;
            let q = if idx & 0x100 != 0 { 0xFF - quarter } else { quarter };
            let att = sin[q] as f64 + env[i] * 4.0;
            let amp = (-att.min(8191.0) / 256.0).exp2() * 8192.0;
            (if idx & 0x200 != 0 { -amp } else { amp }).trunc()
        })
        .collect()
}

/// Operator 1, which on this chip can modulate itself (solved at its fixed point).
fn feedback(phase: &[f64], env: &[f64], fb: i64) -> Vec<f64> {
    if fb <= 0 {
        return fm_op(phase, env, None);
    }
    let beta = PI * 2.0f64.powi(fb as i32 - 7);
    let two_pi = 2.0 * PI;
    let mut shifted = Vec::with_capacity(phase.len());
    for i in 0..phase.len() {
        let depth = beta * (-env[i] * 4.0 / 256.0).exp2();
        let theta = two_pi * phase[i];
        let mut y = theta.sin();
        for _ in 0..8 {
            y = (theta + depth * y).sin();
        }
        shifted.push(phase[i] + depth * y / two_pi);
    }
    fm_op(&shifted, env, None)
}

fn add(a: &[f64], b: &[f64]) -> Vec<f64> {
    a.iter().zip(b.iter()).map(|(x, y)| x + y).collect()
}

fn voice(phase: &[Vec<f64>; 4], env: &[Vec<f64>; 4], alg: usize, fb: i64) -> Vec<f64> {
    let o1 = feedback(&phase[0], &env[0], fb);
    let (p, e) = (phase, env);
    match alg {
        0 => {
            let a = fm_op(&p[1], &e[1], Some(&o1));
            let b = fm_op(&p[2], &e[2], Some(&a));
            fm_op(&p[3], &e[3], Some(&b))
        }
        1 => {
            let a = fm_op(&p[1], &e[1], None);
            let b = fm_op(&p[2], &e[2], Some(&add(&o1, &a)));
            fm_op(&p[3], &e[3], Some(&b))
        }
        2 => {
            let a = fm_op(&p[1], &e[1], None);
            let b = fm_op(&p[2], &e[2], Some(&a));
            fm_op(&p[3], &e[3], Some(&add(&o1, &b)))
        }
        3 => {
            let a = fm_op(&p[1], &e[1], Some(&o1));
            let b = fm_op(&p[2], &e[2], None);
            fm_op(&p[3], &e[3], Some(&add(&a, &b)))
        }
        4 => {
            let a = fm_op(&p[1], &e[1], Some(&o1));
            let b = fm_op(&p[2], &e[2], None);
            let c = fm_op(&p[3], &e[3], Some(&b));
            add(&a, &c)
        }
        5 => {
            let a = fm_op(&p[1], &e[1], Some(&o1));
            let b = fm_op(&p[2], &e[2], Some(&o1));
            let c = fm_op(&p[3], &e[3], Some(&o1));
            add(&add(&a, &b), &c)
        }
        6 => {
            let a = fm_op(&p[1], &e[1], Some(&o1));
            let b = fm_op(&p[2], &e[2], None);
            let c = fm_op(&p[3], &e[3], None);
            add(&add(&a, &b), &c)
        }
        _ => {
            let a = fm_op(&p[1], &e[1], None);
            let b = fm_op(&p[2], &e[2], None);
            let c = fm_op(&p[3], &e[3], None);
            add(&add(&add(&o1, &a), &b), &c)
        }
    }
}

fn lowpass(y: &[f64], hz: f64, sr: f64) -> Vec<f64> {
    util::lowpass8_f64(y, hz, sr, FftLen::Double)
}

fn highpass_f32(y: &[f32], hz: f64, sr: f64) -> Vec<f64> {
    if y.len() < 32 || hz <= 0.0 {
        return y.iter().map(|v| *v as f64).collect();
    }
    let n = util::pow2_ceil(y.len() * 2);
    let f = np::rfftfreq(n, 1.0 / sr);
    let mut spec = np::rfft_f32(y, n);
    for (s, fr) in spec.iter_mut().zip(f.iter()) {
        *s *= 1.0 - 1.0 / (1.0 + (fr / hz).powf(4.0));
    }
    let mut out = np::irfft(&spec, n);
    out.truncate(y.len());
    out
}

fn to_sr(x: &[f64], src: f64, dst: f64) -> Vec<f32> {
    if (src - dst).abs() < 1e-6 || x.len() < 2 {
        return x.iter().map(|v| *v as f32).collect();
    }
    let filtered;
    let x = if dst < src {
        filtered = lowpass(x, 0.45 * dst, src);
        &filtered[..]
    } else {
        x
    };
    let n = (util::py_round(x.len() as f64 * dst / src).max(1)) as usize;
    let pos: Vec<f64> = (0..n).map(|i| i as f64 * src / dst).collect();
    np::interp_arange(&pos, x).iter().map(|v| *v as f32).collect()
}

/// The dead zone the chip's output never quite crosses.
pub fn ladder(y: &[f32], gap: f64) -> Vec<f32> {
    if gap <= 0.0 || y.is_empty() {
        return y.to_vec();
    }
    let g = f32c(gap);
    let eps = f32c(1e-6);
    y.iter()
        .map(|v| {
            if v.abs() < eps {
                *v
            } else {
                let sign = if *v > 0.0 { 1.0f32 } else if *v < 0.0 { -1.0 } else { 0.0 };
                *v + sign * g
            }
        })
        .collect()
}

/// What comes out of the console, rather than out of the chip.
pub fn output(y: &[f32], sr: u32, gap: f64) -> Vec<f32> {
    highpass_f32(&ladder(y, gap), 25.0, sr as f64).iter().map(|v| *v as f32).collect()
}

/// Output at *rate* samples a second, held flat between them.
pub fn hold(y: &[f32], rate: f64, sr: u32) -> Vec<f32> {
    let step = (util::py_round(sr as f64 / rate).max(1)) as usize;
    if step == 1 {
        return y.to_vec();
    }
    util::hold_samples(y, step)
}

/// The chip's PCM channel: a sample played the way the Mega Drive played one.
pub fn dac(y: &[f32], rate: f64, sr: u32, gap: f64) -> Vec<f32> {
    if y.is_empty() {
        return Vec::new();
    }
    let c = f32c(128.0);
    let held: Vec<f32> = hold(y, rate, sr).iter().map(|v| (*v * c).round_ties_even() / c).collect();
    output(&held, sr, gap)
}

// ── Drums off the sample channel ─────────────────────────────────────────────

fn band_noise(n: usize, sr: f64, lo: f64, hi: f64, seed: u64) -> Vec<f64> {
    let mut rng = np::Rng::new(seed);
    let noise = rng.standard_normal_vec(n);
    let mut spec = np::rfft(&noise, n);
    let fr = np::rfftfreq(n, 1.0 / sr);
    for (s, f) in spec.iter_mut().zip(fr.iter()) {
        let shape = 1.0 / (1.0 + (lo / f.max(1.0)).powf(4.0)) / (1.0 + (f / hi).powf(4.0));
        *s *= shape;
    }
    let y = np::irfft(&spec, n);
    let peak = np::abs_max_f64(&y) + 1e-12;
    y.iter().map(|v| v / peak).collect()
}

fn synth_kick_sample(
    n: usize,
    srf: f64,
    base_hz: f64,
    sweep_hz: f64,
    sweep_tau: f64,
    body_tau: f64,
    click_hz: f64,
    click_tau: f64,
    click_amp: f64,
) -> Vec<f64> {
    let mut cum = 0.0f64;
    (0..n)
        .map(|i| {
            let t = i as f64 / srf;
            cum += base_hz + sweep_hz * (-t / sweep_tau).exp();
            let sub = (2.0 * PI * cum / srf).sin() * (-t / body_tau).exp();
            let click = (2.0 * PI * click_hz * t).sin() * (-t / click_tau).exp();
            sub + click_amp * click
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn synth_snare_sample(
    n: usize,
    srf: f64,
    body_hz: f64,
    sweep_hz: f64,
    sweep_tau: f64,
    body_tau: f64,
    body_mix: f64,
    lo: f64,
    hi: f64,
    seed: u64,
    fast_tau: f64,
    slow_tau: f64,
    fast_mix: f64,
    slow_mix: f64,
    gate_at: Option<f64>,
) -> Vec<f64> {
    let wires = band_noise(n, srf, lo, hi, seed);
    let mut cum = 0.0f64;
    (0..n)
        .map(|i| {
            let t = i as f64 / srf;
            cum += body_hz + sweep_hz * (-t / sweep_tau).exp();
            let body = (2.0 * PI * cum / srf).sin() * (-t / body_tau).exp();
            let mut env = fast_mix * (-t / fast_tau).exp() + slow_mix * (-t / slow_tau).exp();
            if let Some(gt) = gate_at {
                if t < gt {
                    env = env.max(0.55);
                } else {
                    env *= (-(t - gt) / 0.018).exp();
                }
            }
            body_mix * body + wires[i] * env
        })
        .collect()
}

fn synth_hat_sample(
    n: usize,
    srf: f64,
    lo: f64,
    hi: f64,
    seed: u64,
    decay: f64,
    metallic_hz: &[f64],
    metallic_mix: f64,
) -> Vec<f64> {
    let noise = band_noise(n, srf, lo, hi, seed);
    (0..n)
        .map(|i| {
            let t = i as f64 / srf;
            let ring = if metallic_hz.is_empty() {
                0.0
            } else {
                metallic_hz.iter().map(|hz| (2.0 * PI * hz * t).sin()).sum::<f64>() / metallic_hz.len() as f64
            };
            (noise[i] + metallic_mix * ring) * (-t / decay).exp()
        })
        .collect()
}

fn synth_cymbal_sample(
    n: usize,
    srf: f64,
    lo: f64,
    hi: f64,
    seed: u64,
    freqs: &[f64],
    ring_mix: f64,
    fast_tau: f64,
    slow_tau: f64,
) -> Vec<f64> {
    let noise = band_noise(n, srf, lo, hi, seed);
    (0..n)
        .map(|i| {
            let t = i as f64 / srf;
            let ring = freqs.iter().map(|hz| (2.0 * PI * hz * t).sin()).sum::<f64>() / freqs.len() as f64;
            (noise[i] + ring_mix * ring) * (0.35 * (-t / fast_tau).exp() + 0.65 * (-t / slow_tau).exp())
        })
        .collect()
}

fn drum_sample(name: &str, sr: u32) -> std::sync::Arc<Vec<f32>> {
    static CACHE: OnceLock<Mutex<HashMap<(String, u32), std::sync::Arc<Vec<f32>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().unwrap().get(&(name.to_string(), sr)) {
        return hit.clone();
    }
    let srf = sr as f64;
    let (n, mut y): (usize, Vec<f64>) = match name {
        "md-snare" => {
            let n = (0.30 * srf) as usize;
            let t: Vec<f64> = (0..n).map(|i| i as f64 / srf).collect();
            let mut cum = 0.0f64;
            let body: Vec<f64> = t
                .iter()
                .map(|&tv| {
                    cum += 180.0 + 110.0 * (-tv / 0.010).exp();
                    (2.0 * PI * cum / srf).sin() * (-tv / 0.045).exp()
                })
                .collect();
            let wires = band_noise(n, srf, 1400.0, 9000.0, 7);
            let y = (0..n)
                .map(|i| {
                    let w = wires[i] * (0.55 * (-t[i] / 0.012).exp() + 0.75 * (-t[i] / 0.085).exp());
                    0.62 * body[i] + w
                })
                .collect();
            (n, y)
        }
        "md-hat" => {
            let n = (0.12 * srf) as usize;
            let noise = band_noise(n, srf, 6500.0, 16000.0, 11);
            let y = (0..n).map(|i| noise[i] * (-(i as f64 / srf) / 0.022).exp()).collect();
            (n, y)
        }
        "s2-snare" => {
            let n = (0.26 * srf) as usize;
            (n, synth_snare_sample(n, srf, 195.0, 135.0, 0.008, 0.036, 0.72, 1300.0, 7800.0, 21, 0.010, 0.068, 0.65, 0.60, None))
        }
        "s2-hat" => {
            let n = (0.09 * srf) as usize;
            (n, synth_hat_sample(n, srf, 7000.0, 15000.0, 22, 0.016, &[5200.0, 7800.0], 0.14))
        }
        "s2-cymbal" => {
            let n = (0.85 * srf) as usize;
            (n, synth_cymbal_sample(n, srf, 2800.0, 13500.0, 23, &[2900.0, 4410.0, 6180.0], 0.22, 0.025, 0.30))
        }
        "s3k-kick" => {
            let n = (0.24 * srf) as usize;
            (n, synth_kick_sample(n, srf, 48.0, 132.0, 0.014, 0.095, 1900.0, 0.003, 0.35))
        }
        "s3k-snare" => {
            let n = (0.28 * srf) as usize;
            (n, synth_snare_sample(n, srf, 210.0, 150.0, 0.009, 0.042, 0.68, 1800.0, 11000.0, 31, 0.014, 0.075, 0.70, 0.65, Some(0.085)))
        }
        "s3k-hat" => {
            let n = (0.10 * srf) as usize;
            (n, synth_hat_sample(n, srf, 7500.0, 16500.0, 32, 0.019, &[6100.0, 9200.0], 0.12))
        }
        "s3k-cymbal" => {
            let n = (0.95 * srf) as usize;
            (n, synth_cymbal_sample(n, srf, 3600.0, 15500.0, 33, &[3600.0, 5240.0, 7110.0], 0.20, 0.020, 0.34))
        }
        "s3k-perc" => {
            let n = (0.20 * srf) as usize;
            let clap = band_noise(n, srf, 1200.0, 9500.0, 34);
            let y = (0..n)
                .map(|i| {
                    let t = i as f64 / srf;
                    let burst = [0.0, 0.011, 0.022]
                        .iter()
                        .map(|&d| if t >= d { (-(t - d) / 0.009).exp() } else { 0.0 })
                        .sum::<f64>();
                    let rim = (2.0 * PI * 1180.0 * t).sin() * (-t / 0.012).exp();
                    clap[i] * (0.55 * burst + 0.45 * (-t / 0.042).exp()) + 0.45 * rim
                })
                .collect();
            (n, y)
        }
        "sor2-kick" => {
            let n = (0.32 * srf) as usize;
            (n, synth_kick_sample(n, srf, 45.0, 105.0, 0.018, 0.135, 1450.0, 0.004, 0.28))
        }
        "sor2-snare" => {
            let n = (0.30 * srf) as usize;
            (n, synth_snare_sample(n, srf, 190.0, 120.0, 0.011, 0.048, 0.58, 1600.0, 12500.0, 41, 0.016, 0.092, 0.60, 0.78, None))
        }
        "sor2-hat" => {
            let n = (0.14 * srf) as usize;
            (n, synth_hat_sample(n, srf, 8000.0, 17500.0, 42, 0.028, &[6800.0, 10300.0], 0.16))
        }
        "sor2-cymbal" => {
            let n = (1.05 * srf) as usize;
            (n, synth_cymbal_sample(n, srf, 3800.0, 16500.0, 43, &[4120.0, 5890.0, 8130.0], 0.24, 0.028, 0.44))
        }
        "tf4-kick" => {
            let n = (0.20 * srf) as usize;
            (n, synth_kick_sample(n, srf, 56.0, 140.0, 0.008, 0.068, 3200.0, 0.0025, 0.62))
        }
        "tf4-snare" => {
            let n = (0.34 * srf) as usize;
            (n, synth_snare_sample(n, srf, 215.0, 165.0, 0.010, 0.052, 0.66, 1500.0, 13500.0, 51, 0.018, 0.110, 0.75, 0.85, Some(0.125)))
        }
        "tf4-hat" => {
            let n = (0.13 * srf) as usize;
            (n, synth_hat_sample(n, srf, 8500.0, 18000.0, 52, 0.024, &[7100.0, 10900.0, 13200.0], 0.22))
        }
        "tf4-cymbal" => {
            let n = (1.15 * srf) as usize;
            (n, synth_cymbal_sample(n, srf, 3400.0, 17000.0, 53, &[3480.0, 5110.0, 7420.0, 9650.0], 0.28, 0.032, 0.48))
        }
        "cvb-snare" => {
            let n = (0.36 * srf) as usize;
            (n, synth_snare_sample(n, srf, 155.0, 95.0, 0.013, 0.062, 0.74, 1100.0, 8500.0, 61, 0.015, 0.115, 0.50, 0.82, None))
        }
        "cvb-hat" => {
            let n = (0.11 * srf) as usize;
            (n, synth_hat_sample(n, srf, 5800.0, 13500.0, 62, 0.020, &[4650.0, 6920.0], 0.15))
        }
        "cvb-cymbal" => {
            let n = (1.10 * srf) as usize;
            (n, synth_cymbal_sample(n, srf, 2400.0, 13000.0, 63, &[2410.0, 3690.0, 5180.0], 0.26, 0.035, 0.46))
        }
        "md-cymbal" | _ => {
            let n = (1.1 * srf) as usize;
            let noise = band_noise(n, srf, 3200.0, 15000.0, 13);
            let y = (0..n)
                .map(|i| {
                    let t = i as f64 / srf;
                    let mut ring = 0.0f64;
                    for hz in [3150.0f64, 4730.0, 6410.0] {
                        ring += (2.0 * PI * hz * t).sin();
                    }
                    let ring = ring / 3.0;
                    (noise[i] + 0.18 * ring) * (0.35 * (-t / 0.03).exp() + 0.65 * (-t / 0.38).exp())
                })
                .collect();
            (n, y)
        }
    };
    let attack = n.min((0.0015 * srf) as usize);
    let ramp = np::linspace(0.0, 1.0, attack);
    for i in 0..attack {
        y[i] *= ramp[i];
    }
    let peak = np::abs_max_f64(&y) + 1e-12;
    let out: Vec<f32> = y.iter().map(|v| (0.9 * v / peak) as f32).collect();
    let arc = std::sync::Arc::new(out);
    cache.lock().unwrap().insert((name.to_string(), sr), arc.clone());
    arc
}

fn sample_dac_rate(name: &str) -> f64 {
    if name.starts_with("s2-") {
        8300.0
    } else if name.starts_with("s3k-") {
        11000.0
    } else if name.starts_with("sor2-") {
        13800.0
    } else if name.starts_with("tf4-") {
        15600.0
    } else if name.starts_with("cvb-") {
        12000.0
    } else {
        DAC_RATE
    }
}

fn play_sample(name: &str, dur: f64, sr: u32, level: f64, tail: f64) -> Vec<f32> {
    let y = drum_sample(name, sr);
    let n = y.len().min((util::py_round((dur + tail.max(0.0)) * sr as f64).max(2)) as usize);
    let lv = f32c(level.clamp(0.0, 1.0));
    let scaled: Vec<f32> = y[..n].iter().map(|v| *v * lv).collect();
    let mut out = dac(&scaled, sample_dac_rate(name), sr, LADDER_GAP);
    let edge = out.len().min((0.004 * sr as f64) as usize);
    if n < y.len() && edge > 1 {
        util::fade_tail_f32(&mut out, edge);
    }
    out
}

/// *patch* playing *hz*, held down for *dur* seconds, as the chip would.
pub fn render_note(patch: &Patch, hz: f64, dur: f64, sr: u32, level: f64, tail: f64) -> Vec<f32> {
    if SAMPLED_DRUMS.contains(&patch.name) {
        return play_sample(patch.name, dur, sr, level, tail);
    }
    let n = (util::py_round((dur + tail.max(0.0)) * FM_RATE).max(2)) as usize;
    let base = if patch.base_hz != 0.0 { patch.base_hz } else { hz };
    let hz = base * 2.0f64.powf(patch.transpose as f64 / 12.0);
    let midi = 12.0 * (hz.max(1e-6) / 440.0).log2() + 69.0;
    let keycode = (util::py_round(midi).div_euclid(3)).clamp(0, 31);

    let f: Vec<f64> = (0..n)
        .map(|i| {
            if patch.bend != 0.0 {
                let t = i as f64 / FM_RATE;
                hz * 2.0f64.powf(patch.bend * (-t / patch.bend_time).exp() / 12.0)
            } else {
                hz
            }
        })
        .collect();

    let quieter = if level >= 1.0 { 0.0 } else { (-20.0 * level.max(1e-3).log10() / 0.75).min(96.0) };
    let carriers = CARRIERS[patch.alg];

    let mut phase: [Vec<f64>; 4] = Default::default();
    let mut env: [Vec<f64>; 4] = Default::default();
    for (i, o) in patch.ops.iter().enumerate() {
        let cents = DETUNE[(o.dt & 3) as usize] * (if o.dt < 4 { 1.0 } else { -1.0 }) * (1.0 + keycode as f64 / 32.0);
        let mul = if o.mul == 0.0 { 0.5 } else { o.mul };
        let c = 2.0f64.powf(cents / 1200.0);
        let mut cum = 0.0f64;
        phase[i] = f
            .iter()
            .map(|fv| {
                cum += fv * mul * c;
                cum / FM_RATE
            })
            .collect();
        let e = o.envelope(n, keycode, dur * EG_RATE);
        env[i] = if carriers.contains(&i) {
            e.iter().map(|v| (v + quieter * 8.0).min(1023.0)).collect()
        } else {
            e
        };
    }

    let nc = carriers.len() as f64;
    let mixed: Vec<f64> =
        voice(&phase, &env, patch.alg, patch.fb).iter().map(|v| v / 8192.0 / nc * patch.gain).collect();
    let y = to_sr(&mixed, FM_RATE, sr as f64);
    let mut y = output(&y, sr, LADDER_GAP);
    let edge = y.len().min((0.003 * sr as f64) as usize);
    util::fade_tail_f32(&mut y, edge);
    y
}

pub fn patch_for(role: &str, program: Option<u8>) -> &'static Patch {
    const BY_PROGRAM: &[(u8, u8, &str)] = &[
        (0, 7, "piano"), (8, 10, "bell"), (11, 13, "marimba"), (14, 15, "bell"),
        (16, 20, "organ"), (21, 23, "reed"), (24, 28, "clean-guitar"), (29, 31, "dist-guitar"),
        (32, 37, "bass"), (38, 39, "synth-bass"), (40, 44, "strings"), (45, 46, "clean-guitar"),
        (47, 47, "marimba"), (48, 51, "strings"), (52, 54, "choir"), (55, 55, "stab"),
        (56, 63, "brass"), (64, 71, "reed"), (72, 79, "flute"), (80, 80, "square-lead"),
        (81, 81, "lead"), (82, 83, "flute"), (84, 84, "clean-guitar"), (85, 85, "choir"),
        (86, 87, "lead"), (88, 95, "strings"), (96, 103, "bell"), (104, 107, "clean-guitar"),
        (108, 108, "marimba"), (109, 111, "reed"), (112, 119, "marimba"), (120, 127, "lead"),
    ];
    let head = role.split(':').next().unwrap_or("");
    if head == "drums" {
        let group = role.split(':').next_back().unwrap_or("");
        let name = DRUMS.iter().find(|(g, _)| *g == group).map(|(_, n)| *n).unwrap_or("md-perc");
        return patch_by_name(name).unwrap();
    }
    let named = program.and_then(|p| BY_PROGRAM.iter().find(|(lo, hi, _)| *lo <= p && p <= *hi).map(|(_, _, n)| *n));
    if head == "bass" {
        return patch_by_name(if named == Some("synth-bass") { "synth-bass" } else { "bass" }).unwrap();
    }
    if let Some(n) = named {
        if n != "piano" {
            return patch_by_name(n).unwrap();
        }
    }
    let by_role = match head {
        "bass" => Some("bass"),
        "lead" => Some("lead"),
        "chords" => Some("organ"),
        "rhythm" => Some("brass"),
        _ => None,
    };
    patch_by_name(by_role.or(named).unwrap_or("lead")).unwrap()
}

/// The patch `role` gets under Mega Drive `flavour` ("s2", "sor2", …), or
/// `None` when this chip has no such flavour. Flavoured drums come from the
/// per-game kits in [`DRUMS`]; melodic parts from the flavour patches.
pub fn patch_for_flavour(flavour: Option<&str>, role: &str, program: Option<u8>) -> Option<&'static Patch> {
    let flavour = flavour?;
    let head = role.split(':').next().unwrap_or("");
    if head == "drums" {
        let group = role.split(':').next_back().unwrap_or("");
        let prefix = match flavour {
            "s2" => "s2-",
            "sor2" => "sor2-",
            "s3k" => "s3k-",
            "tf4" => "tf4-",
            "cvb" => "cvb-",
            _ => return None,
        };
        return DRUMS
            .iter()
            .find(|(g, n)| *g == group && n.starts_with(prefix))
            .and_then(|(_, n)| patch_by_name(n));
    }
    let _ = program;
    let name = match (flavour, head) {
        ("s2", "bass") => "s2-bass",
        ("s2", "lead") => "s2-lead",
        ("s2", "chords") => "s2-chord",
        ("s2", "rhythm") => "s2-arp",
        ("s3k", "bass") => "s3k-bass",
        ("s3k", "lead") => "s3k-lead",
        ("s3k", "chords") => "s3k-chord",
        ("s3k", "rhythm") => "s3k-rhythm",
        // No ripped SoR2 melodic bank available: its flavour is the drum
        // kit above over the shared melodic patches.
        ("sor2", "bass") => "bass",
        ("sor2", "lead") => "lead",
        ("sor2", "chords" | "rhythm") => "stab",
        _ => return None,
    };
    patch_by_name(name)
}

// `cdiv`/`C64` kept for future filter work parity with the other chips.
#[allow(dead_code)]
fn _unused(_: C64) -> C64 {
    cdiv(C64::new(1.0, 0.0), C64::new(1.0, 0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAME_KITS: &[(&str, &str)] = &[
        ("s2", "Sonic 2"),
        ("s3k", "Sonic 3 & Knuckles"),
        ("sor2", "Streets of Rage 2"),
        ("tf4", "Thunder Force IV"),
        ("cvb", "Castlevania: Bloodlines"),
    ];
    const ROLES: &[(&str, &str)] = &[
        ("kick", "kick"),
        ("snare", "snare"),
        ("hats", "hat"),
        ("toms", "tom"),
        ("cymbals", "cymbal"),
        ("perc", "perc"),
    ];

    #[test]
    fn game_drum_kits_render_distinct_non_silent_audio() {
        assert_eq!(DRUMS.len(), 36);
        assert_eq!(
            &DRUMS[..6],
            &[
                ("kick", "md-kick"),
                ("snare", "md-snare"),
                ("hats", "md-hat"),
                ("toms", "md-tom"),
                ("cymbals", "md-cymbal"),
                ("perc", "md-perc"),
            ]
        );
        for (group, md_name) in &DRUMS[..6] {
            assert_eq!(patch_for(&format!("drums:{group}"), None).name, *md_name);
        }

        let sr = 44100;
        let mut features: Vec<(String, f64, f64)> = Vec::new();
        for &(prefix, game_label) in GAME_KITS {
            for &(group, suffix) in ROLES {
                let name = format!("{prefix}-{suffix}");
                let p = patch_by_name(&name).unwrap_or_else(|| panic!("missing patch {name}"));
                assert!(p.base_hz != 0.0, "{name} has zero base_hz");
                assert!(
                    p.about.contains(game_label),
                    "{name} about ({:?}) missing {game_label}",
                    p.about
                );
                assert!(DRUMS.contains(&(group, p.name)), "{name} missing from DRUMS");

                let y = render_note(p, 440.0, 0.18, sr, 0.85, 0.18);
                assert!(!y.is_empty(), "{name} rendered empty");
                assert!(y.iter().all(|v| v.is_finite()), "{name} produced non-finite sample");

                let rms = (y.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / y.len() as f64).sqrt();
                assert!(rms > 0.005, "{name} is too quiet/silent: rms={rms}");

                let zcr = y
                    .windows(2)
                    .filter(|w| (w[0] >= 0.0) != (w[1] >= 0.0))
                    .count() as f64
                    / (y.len().max(2) - 1) as f64;
                features.push((name, rms, zcr));
            }
        }
        assert_eq!(features.len(), 30);

        // Every one of the 30 patches must be distinct in (rms, zcr) space.
        for i in 0..features.len() {
            for j in (i + 1)..features.len() {
                let (ref ni, ri, zi) = features[i];
                let (ref nj, rj, zj) = features[j];
                let diff = (ri - rj).abs() + (zi - zj).abs();
                assert!(
                    diff > 1e-3,
                    "{ni} (rms={ri:.4}, zcr={zi:.4}) and {nj} (rms={rj:.4}, zcr={zj:.4}) too similar"
                );
            }
        }
    }

    #[test]
    fn game_bass_patches_render_distinct_non_silent_audio_at_110hz() {
        const BASSES: &[&str] = &[
            "sor2-bass",
            "s3k-ice-bass",
            "tf4-bass",
            "cvb-bass",
            "s1-green-bass",
            "outrun-bass",
        ];
        let sr = 44100;
        let mut features: Vec<(&str, f64, f64)> = Vec::new();
        for &name in BASSES {
            let p = patch_by_name(name).unwrap_or_else(|| panic!("missing bass patch {name}"));
            assert_eq!(p.base_hz, 0.0, "{name} should be melodic (base_hz == 0.0)");
            assert!(DRUMS.iter().all(|(_, d)| *d != name), "{name} should not be in DRUMS");

            let y = render_note(p, 110.0, 0.25, sr, 0.85, 0.18);
            assert!(!y.is_empty(), "{name} rendered empty");
            assert!(y.iter().all(|v| v.is_finite()), "{name} produced non-finite sample");
            let rms = (y.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / y.len() as f64).sqrt();
            assert!(rms > 0.02, "{name} too quiet: rms={rms}");
            let zcr = y
                .windows(2)
                .filter(|w| (w[0] >= 0.0) != (w[1] >= 0.0))
                .count() as f64
                / (y.len().max(2) - 1) as f64;
            features.push((name, rms, zcr));
        }

        for i in 0..features.len() {
            for j in (i + 1)..features.len() {
                let (ni, ri, zi) = features[i];
                let (nj, rj, zj) = features[j];
                let diff = (ri - rj).abs() + (zi - zj).abs();
                assert!(
                    diff > 1e-3,
                    "{ni} (rms={ri:.4}, zcr={zi:.4}) and {nj} (rms={rj:.4}, zcr={zj:.4}) too similar"
                );
            }
        }
    }
}
