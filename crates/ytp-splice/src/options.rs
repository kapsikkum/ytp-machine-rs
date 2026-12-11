//! What a person generating a sentence may change, each value held to its
//! range (`OPTIONS` / `generation_options` in `app/generate.py`).

use serde_json::{json, Value};

pub const WORD_GAP: f64 = 0.03;
pub const STOP_PAUSE: f64 = 0.50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpliceMode {
    Strict,
    Loose,
    Desperate,
}

impl SpliceMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            SpliceMode::Strict => "strict",
            SpliceMode::Loose => "loose",
            SpliceMode::Desperate => "desperate",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "strict" => Some(SpliceMode::Strict),
            "loose" => Some(SpliceMode::Loose),
            "desperate" => Some(SpliceMode::Desperate),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GenerationOptions {
    pub speed: f64,
    pub pitch: f64,
    pub word_gap: f64,
    pub sentence_pause: f64,
    pub stretch: f64,
    pub clean_takes: bool,
    pub phrases: bool,
    pub tone_match: f64,
    pub sing: bool,
    pub sing_key: f64,
    pub sing_shape: f64,
    pub sing_amount: f64,
    pub sing_vibrato: f64,
    pub sing_cute: f64,
    pub sing_midi: String,
    pub sing_part: String,
    pub vocode: bool,
    pub pause_style: f64,
    pub chaos: f64,
    pub seed: String,
    pub splice_mode: Option<SpliceMode>,
    pub max_units: Option<usize>,
    pub trim_start_ms: f64,
    pub trim_end_ms: f64,
}

impl Default for GenerationOptions {
    fn default() -> Self {
        Self::from_json(&Value::Null)
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn as_float(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(*b as u8 as f64),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// All options from the Python app (including singing, vocode, and per-request
/// splice overrides) are supported; retained as a no-op helper for API parity.
pub fn is_removed_option(_key: &str) -> bool {
    false
}

/// Deprecated option names present in `given` (always empty now that singing
/// and vocoding are supported).
pub fn removed_options(_given: &Value) -> Vec<String> {
    Vec::new()
}

impl GenerationOptions {
    /// `generation_options(given)`: defaults filled in, values pulled into range.
    pub fn from_json(given: &Value) -> Self {
        let num = |key: &str, default: f64, lo: f64, hi: f64| -> f64 {
            let v = given
                .get(key)
                .map_or(Some(default), as_float)
                .unwrap_or(default);
            let v = if v.is_nan() { default } else { v };
            v.max(lo).min(hi)
        };
        let flag = |key: &str, default: bool| -> bool {
            given.get(key).map_or(default, truthy)
        };
        let text = |key: &str| -> String {
            let raw = match given.get(key) {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
            };
            raw.chars()
                .filter(|&c| ytp_text::is_word_char(c) || c == '.' || c == '-')
                .take(64)
                .collect()
        };
        let splice_mode = given
            .get("splice_mode")
            .and_then(|v| v.as_str())
            .and_then(SpliceMode::parse);
        let max_units = given
            .get("max_units")
            .and_then(as_float)
            .filter(|f| f.is_finite())
            .map(|f| (f.round() as isize).clamp(2, 24) as usize);

        Self {
            speed: num("speed", 1.0, 0.5, 2.0),
            pitch: num("pitch", 0.0, -12.0, 12.0),
            word_gap: num("word_gap", WORD_GAP, 0.0, 0.6),
            sentence_pause: num("sentence_pause", STOP_PAUSE, 0.0, 2.0),
            stretch: num("stretch", 0.09, 0.02, 0.35),
            clean_takes: flag("clean_takes", true),
            phrases: flag("phrases", true),
            tone_match: num("tone_match", 0.6, 0.0, 1.0),
            sing: flag("sing", false),
            sing_key: num("sing_key", 0.0, 0.0, 11.0),
            sing_shape: num("sing_shape", 0.0, 0.0, 4.0),
            sing_amount: num("sing_amount", 1.0, 0.0, 1.0),
            sing_vibrato: num("sing_vibrato", 0.0, 0.0, 1.0),
            sing_cute: num("sing_cute", 0.0, 0.0, 1.0),
            sing_midi: text("sing_midi"),
            sing_part: text("sing_part"),
            vocode: flag("vocode", false),
            pause_style: num("pause_style", 0.0, 0.0, 2.0),
            chaos: num("chaos", 0.0, 0.0, 1.0),
            seed: text("seed"),
            splice_mode,
            max_units,
            trim_start_ms: num("trim_start_ms", 0.0, 0.0, 150.0),
            trim_end_ms: num("trim_end_ms", 0.0, 0.0, 150.0),
        }
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({
            "speed": self.speed,
            "pitch": self.pitch,
            "word_gap": self.word_gap,
            "sentence_pause": self.sentence_pause,
            "stretch": self.stretch,
            "clean_takes": self.clean_takes,
            "phrases": self.phrases,
            "tone_match": self.tone_match,
            "sing": self.sing,
            "sing_key": self.sing_key,
            "sing_shape": self.sing_shape,
            "sing_amount": self.sing_amount,
            "sing_vibrato": self.sing_vibrato,
            "sing_cute": self.sing_cute,
            "sing_midi": self.sing_midi,
            "sing_part": self.sing_part,
            "vocode": self.vocode,
            "pause_style": self.pause_style,
            "chaos": self.chaos,
            "seed": self.seed,
        });
        if let Some(m) = self.splice_mode {
            v["splice_mode"] = json!(m.as_str());
        }
        if let Some(u) = self.max_units {
            v["max_units"] = json!(u);
        }
        if self.trim_start_ms > 0.0 {
            v["trim_start_ms"] = json!(self.trim_start_ms);
        }
        if self.trim_end_ms > 0.0 {
            v["trim_end_ms"] = json!(self.trim_end_ms);
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_and_defaults() {
        let o = GenerationOptions::from_json(&json!({
            "speed": 9, "pitch": "x", "word_gap": -1, "phrases": 0, "seed": "a b/c.d", "chaos": 0.5,
            "trim_start_ms": -10, "trim_end_ms": 999
        }));
        assert_eq!(o.speed, 2.0);
        assert_eq!(o.pitch, 0.0);
        assert_eq!(o.word_gap, 0.0);
        assert!(!o.phrases);
        assert!(o.clean_takes);
        assert_eq!(o.seed, "abc.d");
        assert_eq!(o.chaos, 0.5);
        assert_eq!(o.trim_start_ms, 0.0);
        assert_eq!(o.trim_end_ms, 150.0);
        assert_eq!(GenerationOptions::default().trim_start_ms, 0.0);
        assert_eq!(GenerationOptions::default().trim_end_ms, 0.0);
        let j = o.to_json();
        assert!(j.get("trim_start_ms").is_none());
        assert_eq!(j["trim_end_ms"], 150.0);
    }

    #[test]
    fn sing_and_vocode_are_gone() {
        let given = json!({
            "speed": 1.2,
            "sing": true,
            "sing_key": 19,
            "sing_shape": 99,
            "sing_amount": -1,
            "sing_vibrato": 0.4,
            "sing_cute": 2.0,
            "sing_midi": "song one/a.mid",
            "sing_part": "lead-1",
            "vocode": true,
            "splice_mode": "LOOSE",
            "max_units": 99
        });
        assert!(removed_options(&given).is_empty());
        assert!(!is_removed_option("sing"));
        assert!(!is_removed_option("vocode"));

        let parsed = GenerationOptions::from_json(&given);
        assert!(parsed.sing);
        assert_eq!(parsed.sing_key, 11.0);
        assert_eq!(parsed.sing_shape, 4.0);
        assert_eq!(parsed.sing_amount, 0.0);
        assert_eq!(parsed.sing_vibrato, 0.4);
        assert_eq!(parsed.sing_cute, 1.0);
        assert_eq!(parsed.sing_midi, "songonea.mid");
        assert_eq!(parsed.sing_part, "lead-1");
        assert!(parsed.vocode);
        assert_eq!(parsed.splice_mode, Some(SpliceMode::Loose));
        assert_eq!(parsed.max_units, Some(24));

        let out = parsed.to_json();
        assert_eq!(out["sing"], true);
        assert_eq!(out["vocode"], true);
        assert_eq!(out["splice_mode"], "loose");
        assert_eq!(out["max_units"], 24);
    }
}
