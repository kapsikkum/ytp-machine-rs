// What the generator accepts and how sentence markup parses.
// Mirrors crates/ytp-splice/src/options.rs and crates/ytp-text/src/tokenize.rs.

export interface SliderDef {
  key: string;
  name: string;
  min: number;
  max: number;
  step: number;
  def: number;
  sing?: boolean;
  fmt: (v: number) => string;
  hint: string;
}

export interface ToggleDef {
  key: string;
  name: string;
  def: boolean;
  hint: string;
}

export type Options = Record<string, number | boolean | string>;

export const SLIDERS: SliderDef[] = [
  {
    key: 'speed',
    name: 'speed',
    min: 0.5,
    max: 2,
    step: 0.05,
    def: 1,
    fmt: (v) => `${v.toFixed(2)}×`,
    hint: 'The whole video faster or slower. The voice keeps its pitch.'
  },
  {
    key: 'pitch',
    name: 'pitch',
    min: -12,
    max: 12,
    step: 1,
    def: 0,
    fmt: (v) => (v === 0 ? 'as recorded' : `${v > 0 ? '+' : ''}${v} semitones`),
    hint: 'Higher or lower, at the same speed.'
  },
  {
    key: 'word_gap',
    name: 'gap between words',
    min: 0,
    max: 0.6,
    step: 0.01,
    def: 0.03,
    fmt: (v) => `${Math.round(v * 1000)} ms`,
    hint: 'A held frame and a moment of silence between separate words.'
  },
  {
    key: 'sentence_pause',
    name: 'pause at a full stop',
    min: 0,
    max: 2,
    step: 0.05,
    def: 0.5,
    fmt: (v) => `${v.toFixed(2)} s`,
    hint: 'How long a . ! or ? waits before the next sentence.'
  },
  {
    key: 'chaos',
    name: 'chaos',
    min: 0,
    max: 1,
    step: 0.05,
    def: 0,
    fmt: (v) => (v ? `${Math.round(v * 100)}% of words` : 'none'),
    hint: 'How many words get wrecked at random: shaking, colours, earrape, stutters, boomerangs. The YTP knob.'
  },
  {
    key: 'pause_style',
    name: 'at a full stop',
    min: 0,
    max: 2,
    step: 1,
    def: 0,
    fmt: (v) => ['silent clip', 'freeze frame', 'no pause'][Math.round(v)] ?? String(v),
    hint: 'What happens for the length of the full-stop pause: footage of the speaker being quiet, the last frame held still, or straight on to the next sentence.'
  },
  {
    key: 'tone_match',
    name: 'same tone',
    min: 0,
    max: 1,
    step: 0.05,
    def: 0.6,
    fmt: (v) => (v <= 0 ? 'off' : v >= 1 ? 'strict' : `${Math.round(v * 100)}%`),
    hint: 'Prefer takes said in the same tone of voice — pitch, loudness, pace — and from the same recording, so a sentence does not jump between moods. Needs a corpus whose tone has been measured.'
  },
  {
    key: 'stretch',
    name: 'held letter',
    min: 0.02,
    max: 0.35,
    step: 0.01,
    def: 0.09,
    fmt: (v) => `${Math.round(v * 1000)} ms a letter`,
    hint: 'Type a letter several times — loooong — and it is held this much longer for every extra one.'
  },
  {
    key: 'trim_start_ms',
    name: 'trim starts',
    min: 0,
    max: 150,
    step: 5,
    def: 0,
    fmt: (v) => `${Math.round(v)} ms`,
    hint: 'cut word beginnings later'
  },
  {
    key: 'trim_end_ms',
    name: 'trim ends',
    min: 0,
    max: 150,
    step: 5,
    def: 0,
    fmt: (v) => `${Math.round(v)} ms`,
    hint: 'cut word ends earlier'
  },
  {
    key: 'sing_amount',
    name: 'tune strength',
    min: 0,
    max: 1,
    step: 0.05,
    def: 1,
    sing: true,
    fmt: (v) => (v >= 1 ? 'robot' : v <= 0 ? 'as spoken' : `${Math.round(v * 100)}%`),
    hint: 'How hard each word is pulled onto its note. Full is the autotune sound; less keeps some of the speech in it.'
  },
  {
    key: 'sing_vibrato',
    name: 'vibrato',
    min: 0,
    max: 1,
    step: 0.05,
    def: 0,
    sing: true,
    fmt: (v) => (v ? `${v.toFixed(2)} semitones` : 'none'),
    hint: 'A wobble on held notes, growing in as a singer does.'
  },
  {
    key: 'sing_cute',
    name: 'cute',
    min: 0,
    max: 1,
    step: 0.05,
    def: 0,
    sing: true,
    fmt: (v) => (v ? `${Math.round(v * 100)}%` : 'as recorded'),
    hint: 'Higher, and a smaller throat: the Miku knob.'
  },
  {
    key: 'sing_key',
    name: 'key',
    min: 0,
    max: 11,
    step: 1,
    def: 0,
    sing: true,
    fmt: (v) => ['C', 'C♯', 'D', 'E♭', 'E', 'F', 'F♯', 'G', 'A♭', 'A', 'B♭', 'B'][Math.round(v)] ?? 'C',
    hint: 'With sing on, the key the tune is in.'
  },
  {
    key: 'sing_shape',
    name: 'tune',
    min: 0,
    max: 4,
    step: 1,
    def: 0,
    sing: true,
    fmt: (v) => ['up and down', 'rising', 'falling', 'wandering', 'twinkle twinkle'][Math.round(v)] ?? 'up and down',
    hint: 'With sing on, the shape of the tune: one note a word.'
  }
];

export const TOGGLES: ToggleDef[] = [
  {
    key: 'clean_takes',
    name: 'clean takes',
    def: true,
    hint: 'Prefer recordings of a word said before a pause. Far fewer clipped endings and bits of the next word, at the cost of some variety.'
  },
  {
    key: 'phrases',
    name: 'real phrases',
    def: true,
    hint: 'When several words were said together somewhere, play that recording instead of cutting word by word. Off is choppier.'
  },
  {
    key: 'sing',
    name: 'sing',
    def: false,
    hint: 'Every word tuned onto a note of a tune, autotune style. Held letters make longer notes.'
  },
  {
    key: 'vocode',
    name: 'vocoder',
    def: false,
    hint: 'Every word played by a synth chord that speaks it, robot-choir style. It plays the same tune singing would: the key, the tune shape, a MIDI melody, or a note set on a word.'
  }
];

export const DEFAULTS: Options = {
  ...Object.fromEntries([...SLIDERS, ...TOGGLES].map((o) => [o.key, o.def])),
  sing_midi: '',
  sing_part: '',
  splice_mode: '',
  max_units: 0
};

export const PRESETS: { name: string; opts: Options }[] = [
  { name: 'natural', opts: {} },
  { name: 'choppy', opts: { phrases: false, clean_takes: false, tone_match: 0, word_gap: 0.12, sentence_pause: 0.3 } },
  { name: 'rapid fire', opts: { speed: 1.35, word_gap: 0, sentence_pause: 0.15 } },
  { name: 'chipmunk', opts: { pitch: 7, speed: 1.2 } },
  { name: 'slow and low', opts: { pitch: -5, speed: 0.75, sentence_pause: 0.9 } },
  { name: 'drawn out', opts: { stretch: 0.2, word_gap: 0.08, speed: 0.9 } },
  { name: 'chickenpika', opts: { chaos: 0.55, speed: 1.3, word_gap: 0, sentence_pause: 0.15, phrases: false } },
  { name: 'sing', opts: { sing: true, stretch: 0.15, word_gap: 0.06 } },
  { name: 'miku', opts: { sing: true, sing_cute: 0.8, sing_vibrato: 0.3, stretch: 0.18, word_gap: 0.05, sing_shape: 3 } }
];

const CORPUS_SCOPED_KEYS = new Set(['splice_mode', 'max_units']);

export function isTuned(opts: Options): boolean {
  return Boolean(opts.sing || opts.vocode);
}

/** Defaults plus `o`, keeping only options this build knows. */
export function withDefaults(o: Options): Options {
  const known = Object.fromEntries(Object.entries(o).filter(([k]) => k in DEFAULTS));
  return { ...DEFAULTS, ...known };
}

export function matchesPreset(opts: Options, preset: { opts: Options }): boolean {
  return Object.keys(DEFAULTS)
    .filter((k) => !CORPUS_SCOPED_KEYS.has(k))
    .every((k) => (k in preset.opts ? preset.opts[k] : DEFAULTS[k]) === opts[k]);
}

export function hasCustomTweaks(opts: Options): boolean {
  return !matchesPreset(opts, PRESETS[0]);
}

/** Options object ready for `POST /api/ytp/generate` (omitting empty corpus overrides). */
export function serializeYtpOptions(opts: Options, extraSeed = ''): Record<string, unknown> {
  const out: Record<string, unknown> = { ...opts };
  if (!out.splice_mode) delete out.splice_mode;
  if (!out.max_units || Number(out.max_units) < 2) delete out.max_units;
  if (extraSeed) out.seed = extraSeed;
  return out;
}

// ── Per-word markup & token preview ───────────────────────────────────────────

export interface FxSliderDef {
  key: 'pause' | 'rate' | 'pitch' | 'vol' | 'trim_start' | 'trim_end' | 'note';
  name: string;
  min: number;
  max: number;
  step: number;
  neutral: number;
  fmt: (v: number) => string;
}

export const FX_SLIDERS: FxSliderDef[] = [
  { key: 'pause', name: 'pause after', min: -0.05, max: 3, step: 0.05, neutral: -0.05, fmt: (v) => (v < 0 ? 'the usual gap' : `${v.toFixed(2)} s`) },
  { key: 'rate', name: 'speed', min: 0.5, max: 2, step: 0.05, neutral: 1, fmt: (v) => `${v.toFixed(2)}×` },
  { key: 'pitch', name: 'pitch', min: -12, max: 12, step: 1, neutral: 0, fmt: (v) => (v === 0 ? 'as recorded' : `${v > 0 ? '+' : ''}${v} semitones`) },
  { key: 'vol', name: 'volume', min: -12, max: 12, step: 1, neutral: 0, fmt: (v) => (v === 0 ? 'as recorded' : `${v > 0 ? '+' : ''}${v} dB`) },
  { key: 'trim_start', name: 'trim start', min: 0, max: 150, step: 5, neutral: 0, fmt: (v) => `${Math.round(v)} ms` },
  { key: 'trim_end', name: 'trim end', min: 0, max: 150, step: 5, neutral: 0, fmt: (v) => `${Math.round(v)} ms` }
];

export const NOTE_SLIDER: FxSliderDef = {
  key: 'note',
  name: 'sung note',
  min: -12,
  max: 12,
  step: 1,
  neutral: 0,
  fmt: (v) => (v === 0 ? 'on the tune' : `${v > 0 ? '+' : ''}${v} from the tune`)
};

export const GLITCHES = [
  'shake',
  'punch',
  'spin',
  'rainbow',
  'invert',
  'flip',
  'strobe',
  'crunch',
  'fringe',
  'earrape',
  'wobble',
  'cave',
  'stutter',
  'boom',
  'vocode'
] as const;

export const GLITCH_LABEL: Record<string, string> = {
  boom: 'boomerang',
  vocode: 'vocoder'
};

export const EMPH: [string, string | null][] = [
  ['none', null],
  ['reduced', 'reduced'],
  ['moderate', 'moderate'],
  ['strong', 'strong']
];

export const BOUNDARY_FAULTS: [string, string][] = [
  ['starts late', 'the start of the word is cut off'],
  ['starts early', 'it begins with a bit of the word before'],
  ['ends early', 'the end of the word is cut off'],
  ['ends late', 'it runs on into the next word']
];

export type TokenFx = Record<string, string | number | boolean | undefined>;

export interface ParsedToken {
  base: string;
  note: string | null;
  fx: TokenFx;
  punct: string;
}

const NOTE_MARK = /^(.*?)\^([+-]?\d{1,2}|[A-Ga-g][#b]?-?\d)([.,!?;:"')\]]*)$/;
const FX_MARK = /^(.*?)\{([\w=.,+\- ]*)\}([.,!?;:"')\]]*)$/;

export function splitTok(tok: string): ParsedToken {
  const fx: TokenFx = {};
  let note: string | null = null;
  let punct = '';
  let cur = tok;
  const f = cur.match(FX_MARK);
  if (f && f[1]) {
    cur = f[1];
    punct = f[3];
    for (const item of f[2].split(',')) {
      const [k, v] = item.split('=');
      if (!k) continue;
      const key = k.trim();
      if (!key) continue;
      if (v === undefined) fx[key] = true;
      else {
        const trimmed = v.trim();
        if (!trimmed) continue;
        if (key === 'emph' || key === 'v' || key === 'voice' || key === 'say' || key === 'pron') {
          fx[key] = key === 'pron' ? trimmed.replace(/\s+/g, '-') : trimmed;
        } else {
          const num = Number(trimmed);
          fx[key] = Number.isFinite(num) ? num : trimmed;
        }
      }
    }
  }
  const m = cur.match(NOTE_MARK);
  if (m && m[1]) {
    cur = m[1];
    note = m[2];
    punct = m[3] + punct;
  }
  const b = cur.match(/^(.*?)([.,!?;:"')\]]*)$/);
  return {
    base: b ? b[1] : cur,
    note,
    fx,
    punct: (b ? b[2] : '') + punct
  };
}

export function joinTok({ base, note, fx, punct }: ParsedToken): string {
  const body = Object.entries(fx)
    .filter(([, v]) => v !== undefined && v !== null && v !== false && v !== '')
    .map(([k, v]) => {
      if (v === true) return k;
      const val = k === 'pron' ? String(v).trim().replace(/\s+/g, '-') : v;
      return `${k}=${val}`;
    })
    .join(',');
  return `${base}${note ? `^${note}` : ''}${body ? `{${body}}` : ''}${punct}`;
}

export function tokAt(text: string, ti: number): ParsedToken {
  const list = text.split(/\s+/).filter(Boolean);
  return splitTok(list[ti] ?? '');
}

export function editTokInText(text: string, ti: number | number[], change: (tok: ParsedToken) => void): string {
  const want = new Set(Array.isArray(ti) ? ti : [ti]);
  const parts = text.split(/(\s+)/);
  let n = -1;
  for (let j = 0; j < parts.length; j++) {
    if (j % 2 || !parts[j] || !want.has(++n)) continue;
    const t = splitTok(parts[j]);
    change(t);
    parts[j] = joinTok(t);
  }
  return parts.join('');
}

export function spanRange(a: number, b: number): number[] {
  const lo = Math.min(a, b);
  return Array.from({ length: Math.abs(b - a) + 1 }, (_, k) => lo + k);
}

export function sentenceSpan(text: string, ti: number): number[] {
  const toks = text.split(/\s+/).filter(Boolean);
  const stop = (t: string) => /[.!?]["')\]]*$/.test(splitTok(t).punct);
  let a = ti;
  let b = ti;
  while (a > 0 && !stop(toks[a - 1])) a--;
  while (b < toks.length - 1 && !stop(toks[b])) b++;
  return spanRange(a, b);
}

const UNIT_WORDS: Record<string, string> = {
  km: 'kilometres',
  kmh: 'kilometres per hour',
  kph: 'kilometres per hour',
  mph: 'miles per hour',
  kg: 'kilograms',
  hp: 'horsepower',
  kw: 'kilowatts',
  nm: 'newton metres',
  mm: 'millimetres',
  cm: 'centimetres',
  ml: 'millilitres'
};
const UNITS_AFTER_NUM: Record<string, string> = {
  l: 'litres',
  m: 'metres',
  g: 'grams',
  k: 'thousand',
  t: 'tonnes'
};
const DECADES: Record<string, string> = {
  '20': 'twenties',
  '30': 'thirties',
  '40': 'forties',
  '50': 'fifties',
  '60': 'sixties',
  '70': 'seventies',
  '80': 'eighties',
  '90': 'nineties'
};
const ABBREV: Record<string, string> = { mk: 'mark' };
const STRIP = /^[.,!?;:'"()[\]]+|[.,!?;:'"()[\]]+$/g;

export function unstretch(tok: string, vocab: Record<string, number> | null): string | null {
  const m = tok.match(/^([A-Za-z]+)[.,!?;:'"()\]]*$/);
  if (!m) return null;
  const raw = m[1].toLowerCase();
  if (vocab && raw in vocab) return null;
  const runs: [number, number][] = [];
  raw.replace(/([a-z])\1+/g, (s, _c, off: number) => {
    runs.push([off, s.length]);
    return s;
  });
  const use = runs.filter(([, n]) => n >= 3 || n === 2);
  if (!use.length || use.length > 6) return null;
  let best: string | null = null;
  let bestCount = -1;
  for (let mask = 0; mask < 1 << use.length; mask++) {
    let w = '';
    let at = 0;
    use.forEach(([p, n], k) => {
      w += raw.slice(at, p) + raw[p].repeat((mask >> k) & 1 ? 2 : 1);
      at = p + n;
    });
    w += raw.slice(at);
    const c = (vocab && vocab[w]) || 0;
    if (c > bestCount || (c === bestCount && best !== null && w.length < best.length)) {
      best = w;
      bestCount = c;
    }
  }
  if (!use.some(([, n]) => n >= 3) && !(vocab && best && vocab[best] && best.length > 1)) return null;
  return best === raw ? null : best;
}

export function spokenWords(tok: string, vocab: Record<string, number> | null): (string | { number: string })[] {
  const raw = tok.replace(/[^\w]/g, '').toLowerCase();
  if (raw && vocab && raw in vocab) return [raw];
  const out: (string | { number: string })[] = [];
  for (let atom of tok.split(/[/–—-]+/)) {
    atom = atom.replace(/^[$£€]/, '').replace(/%$/, '').replace(STRIP, '').toLowerCase();
    if (!atom) continue;
    if (/^\d+(\.\d+)?$/.test(atom) || /^\d+(st|nd|rd|th)$/.test(atom)) {
      out.push({ number: atom });
      continue;
    }
    const dec = atom.match(/^(?:19|20)?(\d0)s$/);
    if (dec && DECADES[dec[1]]) {
      out.push(DECADES[dec[1]]);
      continue;
    }
    if (UNIT_WORDS[atom]) {
      out.push(...UNIT_WORDS[atom].split(' '));
      continue;
    }
    if (ABBREV[atom]) {
      out.push(ABBREV[atom]);
      continue;
    }
    const parts = atom.match(/\d+|[a-z]+/g) || [];
    if (parts.length > 1) {
      let afterNum = false;
      for (const p of parts) {
        if (/^\d+$/.test(p)) {
          out.push({ number: p });
          afterNum = true;
          continue;
        }
        out.push(...(UNIT_WORDS[p] || (afterNum && UNITS_AFTER_NUM[p]) || ABBREV[p] || p).split(' '));
        afterNum = false;
      }
      continue;
    }
    const w = atom.replace(/[^\w]/g, '');
    if (w) out.push(w);
  }
  return out;
}

export interface PreviewChip {
  ti: number;
  label: string;
  cls: 'found' | 'splice' | 'noise' | 'missing' | '';
  rev: boolean;
  held?: boolean;
  note: string | null;
  fx: TokenFx | null;
  title: string;
}

export function previewChips(
  text: string,
  vocab: Record<string, number> | null,
  noises: Record<string, number>
): PreviewChip[] {
  const chips: PreviewChip[] = [];
  let ti = -1;

  for (const tok of text.split(/\s+/)) {
    if (!tok) continue;
    ti++;
    const { base, note, fx, punct } = splitTok(tok);
    const hasFx = Object.keys(fx).length > 0 ? fx : null;
    const raw = base + punct;

    let rev = false;
    let cur = raw;
    const r = cur.match(/^~(.+?)~([.!?"')\]]*)$/);
    if (r) {
      rev = true;
      cur = r[1] + r[2];
    }

    const nz = cur.match(/^\*([A-Za-z]+)\*[.!?]*$/);
    if (nz) {
      const k = nz[1].toLowerCase();
      chips.push({
        ti,
        label: `*${k}*`,
        cls: k in noises ? 'noise' : 'splice',
        rev,
        note,
        fx: hasFx,
        title: k in noises ? 'a noise this voice makes' : 'no such noise — the word is said instead'
      });
      continue;
    }

    const held = unstretch(cur, vocab);
    if (held) {
      chips.push({
        ti,
        label: held,
        cls: vocab ? (held in vocab ? 'found' : 'splice') : '',
        rev,
        held: true,
        note,
        fx: hasFx,
        title: `said as "${held}", held`
      });
      continue;
    }

    const expanded = spokenWords(cur, vocab);
    if (expanded.length === 0) {
      const clean = cur.replace(STRIP, '');
      if (clean) {
        chips.push({
          ti,
          label: clean,
          cls: 'missing',
          rev,
          note,
          fx: hasFx,
          title: 'not something this voice can say'
        });
      }
      continue;
    }

    for (const w of expanded) {
      if (typeof w === 'object') {
        chips.push({
          ti,
          label: w.number,
          cls: '',
          rev,
          note,
          fx: hasFx,
          title: 'a number, said in words'
        });
        continue;
      }
      const found = vocab ? w in vocab : null;
      chips.push({
        ti,
        label: w,
        cls: found === null ? '' : found ? 'found' : 'splice',
        rev,
        note,
        fx: hasFx,
        title:
          found === null
            ? ''
            : found
              ? `${vocab![w]} recording${vocab![w] === 1 ? '' : 's'}`
              : 'no recording — built from sounds'
      });
    }
  }
  return chips;
}

/** A word typed as ~word~ is played backwards; simple chip view. */
export function chipsOf(text: string): { word: string; reversed: boolean }[] {
  return text
    .split(/\s+/)
    .filter(Boolean)
    .map((w) => ({ word: w.replace(/^~|~$/g, ''), reversed: /^~.+~$/.test(w) }));
}

export function downloadName(said: string, url: string, jobId?: string | null): string {
  const stem =
    (said || '')
      .replace(/[~*]/g, '')
      .replace(/[^\w\-. ]+/g, ' ')
      .replace(/\s+/g, ' ')
      .trim()
      .slice(0, 60) || 'ytp';
  const idMatch = url.match(/\/jobs\/([^/]+)\/result/) || url.match(/([0-9a-f]{6,})\.(?:mp4|wav|mp3|ogg|mkv|gif)$/i);
  const id = (jobId || (idMatch ? idMatch[1] : '')).slice(0, 12);
  return `${stem}${id ? ' ' + id : ''}.mp4`;
}
