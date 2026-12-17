import { TRACK_COLORS, type Note, type Track } from '#lib/timeline.ts';
import { storage } from '#lib/store.ts';
import type {
  AltTake,
  MidiAnalysis,
  PartAnalysis,
  PartSettingsJson,
  Recommended,
  ToneChoice,
  YtpmvReport
} from '#lib/types.ts';

// What the YTPMV page works on: a MIDI file as the server read it, plus the
// choices made for each part.

export type PartMode = 'perfect' | 'tape' | 'raw';
export type PartSustain = 'note' | 'ring';

export interface PitchMeasure {
  dur?: number;
  duration?: number;
  f0?: number | null;
  midi?: number | null;
  note?: string | null;
  voiced?: number;
  voiced_ratio?: number;
  stability?: number | null;
  stability_cents?: number | null;
  takes?: number;
  source?: string;
}

export interface PartSettingsExt extends PartSettingsJson {
  mode?: string;
  sustain?: string;
  hit?: boolean;
  transpose?: number;
  haas?: boolean;
  chip?: string | null;
  pool?: { text: string; take: number }[];
}

export interface RecommendedExt extends Recommended {
  pitch?: PitchMeasure | null;
}

export interface PartAnalysisExt extends PartAnalysis {
  range?: [string, string] | null;
  median_midi?: number;
  common_midi?: number;
  pan?: number | null;
  polyphony?: number;
  typical_polyphony?: number;
  first?: number | null;
  recommended: RecommendedExt;
  settings: PartSettingsExt;
  program_tones?: Record<string, string[]>;
}

export interface MidiAnalysisExt extends MidiAnalysis {
  tempo_changes?: number;
  voice?: string;
  instruments: MidiAnalysis['instruments'] & {
    machine_of?: Record<string, string>;
  };
  parts: PartAnalysisExt[];
}

export interface PartBaseSnapshot {
  text: string;
  take: number;
  octave: number;
  volume: number;
  pan: number;
  mode: PartMode;
  sustain: PartSustain;
  visible: boolean;
  hit: boolean;
  mute: boolean;
  program: number | null;
  takes: number[];
  pool: { text: string; take: number }[];
}

export interface Part {
  id: string;
  name: string;
  role: string;
  /** the General MIDI instrument name the file gives */
  instrument: string;
  /** GM program patch index (0..127), or null for drums */
  program: number | null;
  isDrums: boolean;
  noteCount: number;
  notes: Note[];
  range: [string, string] | null;
  rangeMidi: [number, number];
  polyphony: number;
  first: number | null;
  /** the word / phrase the voice sings for this part ('' = nothing found) */
  text: string;
  take: number;
  takesCount: number;
  sampleSource: string;
  pitchInfo: PitchMeasure | null;
  /** '' follows the song default voice */
  corpus: string;
  /** '' follows the global chip */
  tone: string;
  octave: number;
  octaveSet: boolean;
  /** percent (0..200) */
  volume: number;
  /** stereo pan (-1..1) */
  pan: number;
  mode: PartMode;
  sustain: PartSustain;
  visible: boolean;
  hit: boolean;
  mute: boolean;
  solo: boolean;
  score: number | null;
  alternatives: AltTake[];
  /** the server's suggestion, to tell what has been changed */
  base: PartBaseSnapshot;
}

export interface Song {
  midiId: string;
  title: string;
  description: string;
  bpm: number;
  tempoChanges: number;
  key: string;
  timeSignature: string;
  duration: number;
  tile_order: string[];
  parts: Part[];
  analysis: MidiAnalysisExt;
}

export const CHIPS = [
  '',
  'md',
  'md-voice',
  'nes',
  'nes-voice',
  'sms',
  'sms-voice',
  'snes',
  'snes-voice',
  'gb',
  'gb-voice',
  'gbc',
  'gbc-voice',
  'opl2',
  'opl2-voice',
  'opl3',
  'opl3-voice',
  'sid',
  'sid-voice',
  'sid8580',
  'sid8580-voice'
];

export const CONSOLE_NAMES: Record<string, string> = {
  md: 'Mega Drive',
  nes: 'NES',
  sms: 'Master System',
  snes: 'SNES',
  gb: 'Game Boy',
  gbc: 'Game Boy Color',
  opl2: 'AdLib OPL2',
  opl3: 'Sound Blaster OPL3',
  sid: 'Commodore 64 (6581)',
  sid8580: 'Commodore 64 (8580)'
};

/** Named instrument banks a chip can be played in, picked next to the chip. */
export const CHIP_FLAVOURS: Record<string, { value: string; label: string }[]> = {
  nes: [{ value: 'smb3', label: 'SMB3' }],
  md: [
    { value: 's2', label: 'Sonic 2' },
    { value: 's3k', label: 'Sonic 3 & Knuckles' },
    { value: 'sor2', label: 'Streets of Rage 2' }
  ],
  gb: [{ value: 'rby', label: 'Pokémon Red/Blue' }],
  gbc: [{ value: 'rby', label: 'Pokémon Red/Blue' }]
};

/** Split `nes-smb3` into its machine and flavour; plain chips have no flavour. */
export function splitChipFlavour(chip: string): { machine: string; flavour: string } {
  for (const [machine, flavours] of Object.entries(CHIP_FLAVOURS)) {
    for (const f of flavours) {
      if (chip === `${machine}-${f.value}`) return { machine, flavour: f.value };
    }
  }
  return { machine: chip, flavour: '' };
}

export const DEFAULT_MACHINE_OF: Record<string, string> = {
  md: 'md',
  nes: 'nes',
  sms: 'sms',
  snes: 'snes',
  gb: 'gb',
  gbc: 'gb',
  opl2: 'opl',
  opl3: 'opl',
  sid: 'sid',
  sid8580: 'sid'
};

export const LAYOUTS: [string, string][] = [
  ['classic', 'Classic grid'],
  ['balanced', 'Balanced grid'],
  ['two-rows', 'Two rows'],
  ['two-columns', 'Two columns'],
  ['strips', 'Vertical strips'],
  ['featured', 'Featured track']
];

export const ROLE_ICON: Record<string, string> = {
  lead: '🎤',
  rhythm: '🎸',
  chords: '🎹',
  bass: '🔊',
  'drums:kick': '🥁',
  'drums:snare': '🥁',
  'drums:hats': '🥁',
  'drums:toms': '🥁',
  'drums:cymbals': '🥁',
  'drums:perc': '🥁'
};

export const ROLE_TEXT: Record<string, string> = {
  lead: 'tune',
  rhythm: 'backing',
  chords: 'chords',
  bass: 'bass',
  'drums:kick': 'kick drum',
  'drums:snare': 'snare',
  'drums:hats': 'hi-hats',
  'drums:toms': 'toms',
  'drums:cymbals': 'cymbals',
  'drums:perc': 'percussion'
};

export const MODE_TEXT: Record<PartMode, string> = {
  perfect: 'pitch perfect',
  tape: 'tape (chipmunk)',
  raw: 'as recorded'
};

export const TONE_TEXT: Record<string, string> = {
  clean: 'voice: as recorded',
  voice: 'voice: as recorded',
  robot: 'robot voice',
  dac: 'voice: Mega Drive DAC',
  dpcm: 'voice: NES DPCM',
  'psg-pcm': 'voice: Master System PCM',
  brr: 'voice: SNES sampler',
  'gb-pcm': 'voice: Game Boy PCM',
  'sb-pcm': 'voice: Sound Blaster 8-bit',
  'sb16-pcm': 'voice: Sound Blaster 16-bit',
  'sid-digi': 'voice: Commodore 64 digi',
  's2-kick': 'Sonic 2 · kick',
  's2-snare': 'Sonic 2 · snare',
  's2-hat': 'Sonic 2 · hi-hat',
  's2-tom': 'Sonic 2 · tom',
  's2-cymbal': 'Sonic 2 · cymbal',
  's2-perc': 'Sonic 2 · perc',
  's3k-kick': 'Sonic 3 & K · kick',
  's3k-snare': 'Sonic 3 & K · snare',
  's3k-hat': 'Sonic 3 & K · hi-hat',
  's3k-tom': 'Sonic 3 & K · tom',
  's3k-cymbal': 'Sonic 3 & K · cymbal',
  's3k-perc': 'Sonic 3 & K · perc',
  'sor2-kick': 'Streets of Rage 2 · kick',
  'sor2-snare': 'Streets of Rage 2 · snare',
  'sor2-hat': 'Streets of Rage 2 · hi-hat',
  'sor2-tom': 'Streets of Rage 2 · tom',
  'sor2-cymbal': 'Streets of Rage 2 · cymbal',
  'sor2-perc': 'Streets of Rage 2 · perc',
  'tf4-kick': 'Thunder Force IV · kick',
  'tf4-snare': 'Thunder Force IV · snare',
  'tf4-hat': 'Thunder Force IV · hi-hat',
  'tf4-tom': 'Thunder Force IV · tom',
  'tf4-cymbal': 'Thunder Force IV · cymbal',
  'tf4-perc': 'Thunder Force IV · perc',
  'cvb-kick': 'Castlevania Bloodlines · kick',
  'cvb-snare': 'Castlevania Bloodlines · snare',
  'cvb-hat': 'Castlevania Bloodlines · hi-hat',
  'cvb-tom': 'Castlevania Bloodlines · tom',
  'cvb-cymbal': 'Castlevania Bloodlines · cymbal',
  'cvb-perc': 'Castlevania Bloodlines · perc',
  bass: 'Chemical Plant · bass',
  'sor2-bass': 'Streets of Rage 2 · Go Straight bass',
  's3k-ice-bass': 'Sonic 3 · Ice Cap bass',
  'tf4-bass': 'Thunder Force IV · Metal Squad bass',
  'cvb-bass': 'Castlevania Bloodlines · Iron Blue bass',
  's1-green-bass': 'Sonic 1 · Green Hill bass',
  'outrun-bass': 'OutRun · Magical Sound bass'
};

export const STAGE_TEXT: Record<string, string> = {
  waiting: 'waiting to start',
  samples: 'cutting samples',
  notes: 'singing notes',
  measuring: 'measuring words',
  tiles: 'loading clips',
  frames: 'drawing frames',
  encoding: 'encoding',
  finished: 'finishing'
};

export const VOWELS = new Set([
  'aa',
  'ae',
  'ah',
  'ao',
  'aw',
  'ay',
  'eh',
  'er',
  'ey',
  'ih',
  'iy',
  'ow',
  'oy',
  'uh',
  'uw'
]);

const NOTE_NAMES = ['C', 'C#', 'D', 'D#', 'E', 'F', 'F#', 'G', 'G#', 'A', 'A#', 'B'];

export function noteName(midi: number): string {
  const m = Math.round(midi);
  return `${NOTE_NAMES[((m % 12) + 12) % 12]}${Math.floor(m / 12) - 1}`;
}

export function fmtOct(o: number): string {
  return o > 0 ? `+${o}` : `${o}`;
}

export function soundsVoice(chip: string): boolean {
  return !chip || chip.endsWith('-voice');
}

export function effectiveChipFor(chip: string, synth: boolean): string {
  if (!synth) return chip;
  if (!chip) return 'md';
  return chip.endsWith('-voice') ? chip.replace(/-voice$/, '') || 'md' : chip;
}

export function machineOf(analysis: MidiAnalysisExt | undefined, chip: string): string | null {
  if (!chip || soundsVoice(chip)) return null;
  const key = chip.split('-')[0] ?? '';
  return analysis?.instruments?.machine_of?.[key] ?? DEFAULT_MACHINE_OF[key] ?? null;
}

function asMode(value: string | undefined, isDrums: boolean): PartMode {
  if (value === 'perfect' || value === 'tape' || value === 'raw') return value;
  return isDrums ? 'raw' : 'perfect';
}

function asSustain(value: string | undefined, isDrums: boolean): PartSustain {
  if (value === 'note' || value === 'ring') return value;
  return isDrums ? 'ring' : 'note';
}

function notesOf(p: PartAnalysis): Note[] {
  const [lo, hi] = p.range_midi;
  const span = Math.max(1, hi - lo);
  return p.activity.map(([t, d, pitch]) => ({
    t,
    d,
    p: 0.12 + 0.76 * Math.min(1, Math.max(0, (pitch - lo) / span))
  }));
}

function partOf(p: PartAnalysisExt): Part {
  const s = p.settings;
  const text = s.text ?? '';
  const volume = Math.round((s.volume ?? 1) * 100);
  const pan = typeof s.pan === 'number' && Number.isFinite(s.pan) ? s.pan : 0;
  const mode = asMode(s.mode ?? p.recommended?.mode, p.is_drums);
  const sustain = asSustain(s.sustain, p.is_drums);
  const visible = s.visible ?? text !== '';
  const hit = s.hit ?? p.is_drums;
  const program = s.program ?? null;
  const takes = Array.isArray(s.takes) ? s.takes : [s.take ?? 0];
  const pool = Array.isArray(s.pool) ? s.pool : [];
  const pitchInfo = p.recommended?.pitch ?? null;

  return {
    id: p.id,
    name: p.name,
    role: p.role,
    instrument: p.instrument || p.name,
    program,
    isDrums: p.is_drums,
    noteCount: p.notes,
    notes: notesOf(p),
    range: p.range ?? null,
    rangeMidi: p.range_midi ?? [48, 72],
    polyphony: p.polyphony ?? 1,
    first: p.first ?? p.activity?.[0]?.[0] ?? null,
    text,
    take: s.take ?? 0,
    takesCount: Math.max(1, takes.length),
    sampleSource: '',
    pitchInfo,
    corpus: '',
    tone: '',
    octave: s.octave ?? 0,
    octaveSet: false,
    volume,
    pan,
    mode,
    sustain,
    visible,
    hit,
    mute: s.mute ?? false,
    solo: false,
    score: p.recommended?.score ?? null,
    alternatives: p.recommended?.alternatives ?? [],
    base: {
      text,
      take: s.take ?? 0,
      octave: s.octave ?? 0,
      volume,
      pan,
      mode,
      sustain,
      visible,
      hit,
      mute: s.mute ?? false,
      program,
      takes,
      pool
    }
  };
}

export function fromAnalysis(a: MidiAnalysis): Song {
  const ext = a as MidiAnalysisExt;
  const parts = ext.parts.map(partOf);
  return {
    midiId: ext.midi_id,
    title: ext.title || 'Untitled MIDI',
    description: ext.description ?? '',
    bpm: ext.bpm,
    tempoChanges: ext.tempo_changes ?? 0,
    key: ext.key ?? '',
    timeSignature: ext.time_signature ?? '4/4',
    duration: ext.duration,
    tile_order: parts.map((p) => p.id),
    parts,
    analysis: ext
  };
}

/** A refreshed suggestion for one part (after its voice changed). */
export function suggest(
  part: Part,
  rec: RecommendedExt,
  settings: PartSettingsExt
): void {
  const text = rec.text ?? settings.text ?? '';
  const take = rec.take ?? settings.take ?? 0;
  const octave = settings.octave ?? rec.octave ?? 0;
  const mode = asMode(settings.mode ?? rec.mode, part.isDrums);
  const takes = Array.isArray(settings.takes) ? settings.takes : (rec.takes ?? [take]);
  const pool = Array.isArray(settings.pool) ? settings.pool : (rec.pool ?? []);

  part.text = text;
  part.take = take;
  part.takesCount = Math.max(1, takes.length);
  part.score = rec.score ?? null;
  part.alternatives = rec.alternatives ?? [];
  part.pitchInfo = rec.pitch ?? null;
  part.sampleSource = '';
  if (!part.octaveSet) part.octave = octave;
  if (part.mode === part.base.mode) part.mode = mode;

  part.base.text = text;
  part.base.take = take;
  part.base.octave = octave;
  part.base.mode = mode;
  part.base.takes = takes;
  part.base.pool = pool;
}

export function resetPartToBase(part: Part): void {
  part.text = part.base.text;
  part.take = part.base.take;
  part.takesCount = Math.max(1, part.base.takes.length);
  part.sampleSource = '';
  part.corpus = '';
  part.tone = '';
  part.octave = part.base.octave;
  part.octaveSet = false;
  part.volume = part.base.volume;
  part.pan = part.base.pan;
  part.mode = part.base.mode;
  part.sustain = part.base.sustain;
  part.visible = part.base.visible;
  part.hit = part.base.hit;
  part.mute = part.base.mute;
  part.solo = false;
  part.program = part.base.program;
}

/** The tone a part plays with while it follows the chip. */
export function chipToneOf(a: PartAnalysis, chip: string, voice: boolean): string {
  if (!chip) return 'the voice';
  return (voice ? a.chip_tones : a.chip_tones_synth)?.[chip] ?? 'the voice';
}

export function autoTone(
  analysis: MidiAnalysisExt,
  partAnalysis: PartAnalysisExt | undefined,
  part: Part,
  chip: string,
  synth: boolean
): string {
  const c = effectiveChipFor(chip, synth);
  if (!c) return 'clean';
  if (partAnalysis) {
    const prog = part.program ?? partAnalysis.settings?.program ?? 0;
    const perPartProg = partAnalysis.program_tones?.[c]?.[prog];
    if (perPartProg) return perPartProg;
    if (partAnalysis.program_table && !part.isDrums) {
      const tableProg = analysis.program_tones?.[partAnalysis.program_table]?.[c]?.[prog];
      if (tableProg) return tableProg;
    }
    const table = synth && partAnalysis.chip_tones_synth ? partAnalysis.chip_tones_synth : partAnalysis.chip_tones;
    if (table?.[c]) return table[c];
  }
  return 'clean';
}

export function effectiveTone(
  analysis: MidiAnalysisExt,
  partAnalysis: PartAnalysisExt | undefined,
  part: Part,
  chip: string,
  synth: boolean
): string {
  if (part.tone) {
    if (synth && !analysis.instruments.synth.includes(part.tone)) {
      return autoTone(analysis, partAnalysis, part, chip, synth);
    }
    return part.tone;
  }
  return chip || synth ? autoTone(analysis, partAnalysis, part, chip, synth) : 'clean';
}

export function isOnChip(
  analysis: MidiAnalysisExt,
  partAnalysis: PartAnalysisExt | undefined,
  part: Part,
  chip: string,
  synth: boolean
): boolean {
  if (synth) return true;
  const tone = effectiveTone(analysis, partAnalysis, part, chip, synth);
  return analysis.instruments.synth.includes(tone);
}

export function effectiveOctave(part: Part, onChip: boolean): number {
  return onChip && !part.octaveSet ? 0 : part.octave;
}

export function toneLabel(
  analysis: MidiAnalysisExt,
  partAnalysis: PartAnalysisExt | undefined,
  part: Part,
  chip: string,
  synth: boolean
): string {
  const tone = effectiveTone(analysis, partAnalysis, part, chip, synth);
  if ((tone === 'opl2' || tone === 'opl3' || tone === 'snes') && !part.isDrums) {
    const progIdx = part.program ?? partAnalysis?.settings?.program ?? 0;
    const progName = analysis.instruments.programs[progIdx] ?? `Patch ${progIdx}`;
    return `${tone.toUpperCase()} · ${progName}`;
  }
  return TONE_TEXT[tone] || tone.replace(/-/g, ' ');
}

export function instrumentAbout(
  analysis: MidiAnalysisExt,
  partAnalysis: PartAnalysisExt | undefined,
  part: Part,
  chip: string,
  synth: boolean
): string {
  const onChip = isOnChip(analysis, partAnalysis, part, chip, synth);
  const tone = effectiveTone(analysis, partAnalysis, part, chip, synth);
  const ins = analysis.instruments;
  const allChoices: ToneChoice[] = [
    ...ins.voice,
    ...Object.values(ins.machines).flatMap((m) => [...m.melodic, ...m.drums])
  ];
  const found = allChoices.find(([t]) => t === tone);
  return `${onChip ? 'Chip instrument' : 'Recorded voice'} · ${found?.[1] || toneLabel(analysis, partAnalysis, part, chip, synth)}`;
}

export function instrumentGroups(
  analysis: MidiAnalysisExt,
  part: Part,
  chip: string,
  synth: boolean
): { label: string; tones: ToneChoice[] }[] {
  const ins = analysis.instruments;
  const kind = part.isDrums ? 'drums' : 'melodic';
  const own = machineOf(analysis, effectiveChipFor(chip, synth));
  const groups: { label: string; tones: ToneChoice[] }[] = [];
  if (own && ins.machines[own]?.[kind]?.length) {
    groups.push({ label: ins.machines[own].name, tones: ins.machines[own][kind] });
  }
  if (!synth && ins.voice.length) {
    groups.push({ label: 'the voice', tones: ins.voice });
  }
  for (const [key, m] of Object.entries(ins.machines)) {
    if (key === own) continue;
    const list = m[kind];
    if (list.length) groups.push({ label: m.name, tones: list });
  }
  return groups;
}

export function partRangeText(part: Part): string {
  if (part.isDrums) return 'drum kit';
  if (part.range) return `${part.range[0]}–${part.range[1]}`;
  return `${noteName(part.rangeMidi[0])}–${noteName(part.rangeMidi[1])}`;
}

export interface PitchBadge {
  cls: '' | 'good' | 'meh' | 'bad';
  text: string;
  title: string;
}

export function pitchBadge(part: Part, pitch: PitchMeasure | null): PitchBadge | null {
  if (!pitch) {
    if (part.score !== null && part.text === part.base.text && part.take === part.base.take) {
      return {
        cls: '',
        text: `fit ${Math.round(part.score * 100) / 100}`,
        title: 'How well this clip fits the notes of the part'
      };
    }
    if (part.text.trim()) {
      return { cls: '', text: 'chosen by hand', title: 'Custom word or take selected' };
    }
    return null;
  }
  if (part.isDrums) {
    const dur = pitch.duration ?? pitch.dur ?? 0;
    return { cls: '', text: `${dur.toFixed(2)}s hit`, title: 'Measured drum hit duration' };
  }
  const midi = pitch.midi;
  if (midi == null) {
    return {
      cls: 'bad',
      text: 'no pitch — try another take',
      title: "No steady pitch was found — a whisper or a hiss can't be put on a note. Tape mode will still follow the tune."
    };
  }
  const stab = pitch.stability_cents ?? pitch.stability ?? 0;
  const voiced = pitch.voiced_ratio ?? pitch.voiced ?? 1;
  const cls = voiced < 0.35 ? 'bad' : stab < 40 ? 'good' : stab < 120 ? 'meh' : 'bad';
  const word = voiced < 0.35 ? 'mostly noise' : stab < 40 ? 'steady' : stab < 120 ? 'wobbly' : 'all over the place';
  const n = noteName(midi);
  return {
    cls,
    text: `speaks at ${n} · ${word}`,
    title: `The clip is spoken around ${n}. Pitch perfect flattens its wobble onto every note.`
  };
}

export interface ServerPartsOptions {
  chip?: string;
  synth?: boolean;
  defaultVoice?: string;
  applySolo?: boolean;
}

/** The `parts` payload of a preview or render request. */
export function serverParts(song: Song, opts: ServerPartsOptions = {}): Record<string, unknown>[] {
  const chip = opts.chip ?? '';
  const synth = opts.synth ?? false;
  const defaultVoice = opts.defaultVoice ?? '';
  const applySolo = opts.applySolo ?? true;
  const anySolo = song.parts.some((p) => p.solo);

  return song.parts.map((p, idx) => {
    const pa = song.analysis.parts[idx];
    const onChip = isOnChip(song.analysis, pa, p, chip, synth);
    const out: Record<string, unknown> = { id: p.id };
    const text = p.text.trim();

    if (!onChip && !synth) {
      const voice = p.corpus || defaultVoice;
      if (voice) out.corpus = voice;
    }

    if (text) {
      out.text = text;
      out.take = p.take;
      if (text === p.base.text && p.take === p.base.take) {
        if (p.base.takes.length) out.takes = p.base.takes;
        if (p.base.pool.length) out.pool = p.base.pool;
      }
    } else {
      out.take = p.take;
    }

    if (p.tone) out.tone = p.tone;
    if (p.program !== null && p.program !== undefined) out.program = p.program;
    if (!onChip || p.octaveSet) out.octave = p.octave;

    out.volume = Math.round((p.volume / 100) * 1000) / 1000;
    out.pan = Math.round(p.pan * 1000) / 1000;
    out.mode = p.mode;
    out.sustain = p.sustain;
    out.visible = p.visible;
    out.hit = p.hit;
    out.mute = applySolo && anySolo ? !p.solo : p.mute;
    out.solo = p.solo;
    return out;
  });
}

export function toTracks(song: Song, defaultVoice: string, chip: string, synth = false): Track[] {
  return song.parts.map((p, i) => {
    const a = song.analysis.parts[i];
    const onChip = isOnChip(song.analysis, a, p, chip, synth);
    const sub = onChip
      ? toneLabel(song.analysis, a, p, chip, synth)
      : `${p.text || 'no word'} · ${p.corpus || defaultVoice || 'no voice'}`;
    return {
      id: p.id,
      name: p.instrument || p.name,
      kind: 'midi',
      sub: `${p.instrument} · ${sub}`,
      color: TRACK_COLORS[i % TRACK_COLORS.length],
      mute: p.mute,
      solo: p.solo,
      notes: p.notes
    };
  });
}

function normalizePartForSig(p: unknown): Record<string, unknown> {
  const obj = (p ?? {}) as Record<string, unknown>;
  // Handle either Part instances or serverParts payloads consistently.
  if ('noteCount' in obj && 'base' in obj) {
    const part = obj as unknown as Part;
    return {
      id: part.id,
      corpus: part.corpus,
      text: part.text.trim(),
      take: part.take,
      tone: part.tone,
      program: part.program,
      octave: part.octave,
      octaveSet: part.octaveSet,
      volume: part.volume,
      pan: part.pan,
      mode: part.mode,
      sustain: part.sustain,
      visible: part.visible,
      hit: part.hit,
      mute: part.mute
    };
  }
  const copy: Record<string, unknown> = { ...obj };
  delete copy.solo;
  return copy;
}

/** Deterministic arrangement signature for stale-render detection. */
export function arrangementSignature(o: unknown, parts: unknown[]): string {
  const payload = JSON.stringify({
    o,
    parts: (parts ?? []).map(normalizePartForSig)
  });
  let a = 2166136261;
  let b = 2246822519;
  for (let i = 0; i < payload.length; i++) {
    const ch = payload.charCodeAt(i);
    a = Math.imul(a ^ ch, 16777619);
    b = Math.imul(b ^ ch, 3266489917);
  }
  return `${payload.length}:${a >>> 0}:${b >>> 0}`;
}

// ── Per-song localStorage persistence & render history ───────────────────────

export interface SavedPartState {
  text: string;
  take: number;
  corpus: string;
  tone: string;
  program: number | null;
  octave: number;
  octaveSet: boolean;
  volume: number;
  pan: number;
  mode: PartMode;
  sustain: PartSustain;
  visible: boolean;
  hit: boolean;
  mute: boolean;
  solo: boolean;
}

export interface SavedSongOptions {
  chip: string;
  layout: string;
  fit: string;
  center: boolean;
  tile_order: string[];
  len: string;
  speed: string;
  transpose: string;
  vary: string;
  balance: boolean;
  accurate: boolean;
  jitter: boolean;
  flip: boolean;
  flash: boolean;
  dim: boolean;
  labels: boolean;
  draft: boolean;
  synth: boolean;
}

export interface SavedSongProject {
  midiId: string;
  title: string;
  voice: string;
  at: number;
  options: SavedSongOptions;
  parts: Record<string, SavedPartState>;
}

export interface RenderHistoryItem {
  jobId: string;
  resultUrl: string;
  meta: {
    midiId: string;
    title: string;
    signature: string;
    at: number;
    summary: string;
    options: Record<string, unknown>;
    warnings: string[];
    problems: string[];
    report?: YtpmvReport;
  };
}

export interface ActiveRenderJob {
  jobId: string;
  midiId: string;
  title: string;
  signature: string;
  at: number;
  options: Record<string, unknown>;
}

const PROJECTS_KEY = 'ytpmv-projects';
const LAST_MIDI_KEY = 'ytpmv-last-midi';
const HISTORY_KEY = 'ytpmv-render-history';
const ACTIVE_RENDER_KEY = 'ytpmv-active-render';

export function serializePartState(p: Part): SavedPartState {
  return {
    text: p.text,
    take: p.take,
    corpus: p.corpus,
    tone: p.tone,
    program: p.program,
    octave: p.octave,
    octaveSet: p.octaveSet,
    volume: p.volume,
    pan: p.pan,
    mode: p.mode,
    sustain: p.sustain,
    visible: p.visible,
    hit: p.hit,
    mute: p.mute,
    solo: p.solo
  };
}

export function serializeSongState(song: Song, voice: string, options: SavedSongOptions): SavedSongProject {
  const parts: Record<string, SavedPartState> = {};
  for (const p of song.parts) parts[p.id] = serializePartState(p);
  return {
    midiId: song.midiId,
    title: song.title,
    voice,
    at: Date.now(),
    options: { ...options, tile_order: [...song.tile_order] },
    parts
  };
}

export function applySavedProject(song: Song, saved: SavedSongProject): void {
  const order = saved.options?.tile_order;
  if (Array.isArray(order) && order.length) {
    const ids = song.parts.map((p) => p.id);
    song.tile_order = [...new Set([...order, ...ids])].filter((id) => ids.includes(id));
  }
  for (const p of song.parts) {
    const sp = saved.parts?.[p.id];
    if (!sp) continue;
    p.text = typeof sp.text === 'string' ? sp.text : p.text;
    p.take = typeof sp.take === 'number' && Number.isFinite(sp.take) ? Math.max(0, Math.trunc(sp.take)) : p.take;
    p.corpus = typeof sp.corpus === 'string' ? sp.corpus : '';
    p.tone = typeof sp.tone === 'string' ? sp.tone : '';
    if (sp.program === null || typeof sp.program === 'number') p.program = sp.program;
    if (typeof sp.octave === 'number' && Number.isFinite(sp.octave)) p.octave = Math.max(-4, Math.min(4, Math.trunc(sp.octave)));
    p.octaveSet = Boolean(sp.octaveSet);
    if (typeof sp.volume === 'number' && Number.isFinite(sp.volume)) p.volume = Math.max(0, Math.min(200, sp.volume));
    if (typeof sp.pan === 'number' && Number.isFinite(sp.pan)) p.pan = Math.max(-1, Math.min(1, sp.pan));
    p.mode = asMode(sp.mode, p.isDrums);
    p.sustain = asSustain(sp.sustain, p.isDrums);
    if (typeof sp.visible === 'boolean') p.visible = sp.visible;
    if (typeof sp.hit === 'boolean') p.hit = sp.hit;
    if (typeof sp.mute === 'boolean') p.mute = sp.mute;
    if (typeof sp.solo === 'boolean') p.solo = sp.solo;
  }
}

export function loadProjects(): Record<string, SavedSongProject> {
  const raw = storage.get<unknown>(PROJECTS_KEY, {});
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return {};
  return raw as Record<string, SavedSongProject>;
}

export function saveProjects(projects: Record<string, SavedSongProject>): boolean {
  try {
    localStorage.setItem(PROJECTS_KEY, JSON.stringify(projects));
    return true;
  } catch {
    return false;
  }
}

export function loadLastMidi(): string | null {
  return storage.get<string | null>(LAST_MIDI_KEY, null);
}

export function saveLastMidi(midiId: string | null): void {
  storage.set(LAST_MIDI_KEY, midiId);
}

export function loadRenderHistory(): RenderHistoryItem[] {
  const raw = storage.get<unknown>(HISTORY_KEY, []);
  if (!Array.isArray(raw)) return [];
  return raw.filter((item): item is RenderHistoryItem => {
    const it = item as Partial<RenderHistoryItem>;
    return Boolean(it && typeof it.jobId === 'string' && typeof it.resultUrl === 'string' && it.meta?.midiId);
  });
}

export function saveRenderHistory(list: RenderHistoryItem[]): void {
  storage.set(HISTORY_KEY, list.slice(0, 5));
}

export function loadActiveRender(): ActiveRenderJob | null {
  const raw = storage.get<unknown>(ACTIVE_RENDER_KEY, null);
  const job = raw as Partial<ActiveRenderJob> | null;
  if (!job || typeof job.jobId !== 'string' || typeof job.midiId !== 'string') return null;
  return job as ActiveRenderJob;
}

export function saveActiveRender(job: ActiveRenderJob | null): void {
  storage.set(ACTIVE_RENDER_KEY, job);
}

// ── 30-step Undo / Redo stack ────────────────────────────────────────────────

export class UndoHistory {
  readonly maxSteps: number;
  private undoStack: string[] = [];
  private redoStack: string[] = [];
  private currentState = '';
  private lastEditKey = '';
  private lastEditAt = 0;

  constructor(maxSteps = 30) {
    this.maxSteps = maxSteps;
  }

  reset(initialJson: string): void {
    this.undoStack = [];
    this.redoStack = [];
    this.currentState = initialJson;
    this.lastEditKey = '';
    this.lastEditAt = 0;
  }

  record(nextJson: string, editKey = '', coalesceMs = 700): boolean {
    if (!this.currentState) {
      this.currentState = nextJson;
      return false;
    }
    if (nextJson === this.currentState) return false;
    const now = Date.now();
    const coalesced = Boolean(editKey && editKey === this.lastEditKey && now - this.lastEditAt <= coalesceMs);
    if (!coalesced) {
      this.undoStack.push(this.currentState);
      if (this.undoStack.length > this.maxSteps) this.undoStack.shift();
    }
    this.redoStack = [];
    this.currentState = nextJson;
    this.lastEditKey = editKey;
    this.lastEditAt = now;
    return true;
  }

  replaceCurrent(nextJson: string): void {
    this.currentState = nextJson;
    this.lastEditKey = '';
  }

  undo(): string | null {
    const prev = this.undoStack.pop();
    if (prev === undefined) return null;
    if (this.currentState) {
      this.redoStack.push(this.currentState);
      if (this.redoStack.length > this.maxSteps) this.redoStack.shift();
    }
    this.currentState = prev;
    this.lastEditKey = '';
    return prev;
  }

  redo(): string | null {
    const next = this.redoStack.pop();
    if (next === undefined) return null;
    if (this.currentState) {
      this.undoStack.push(this.currentState);
      if (this.undoStack.length > this.maxSteps) this.undoStack.shift();
    }
    this.currentState = next;
    this.lastEditKey = '';
    return next;
  }

  get canUndo(): boolean {
    return this.undoStack.length > 0;
  }

  get canRedo(): boolean {
    return this.redoStack.length > 0;
  }

  get undoCount(): number {
    return this.undoStack.length;
  }

  get redoCount(): number {
    return this.redoStack.length;
  }
}
