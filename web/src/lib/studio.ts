import type { ClipNote, ClipSource, Effect, Project, ProjectClip, ProjectTrack } from './project.ts';
import type { MediaAsset } from './types.ts';

export const MIN_CLIP = 0.05;
const MAX_SPAN = 1e6;
const EPS = 1e-9;

export function roundMs(v: number): number {
  return Math.round(v * 1000) / 1000;
}

export function round6(v: number): number {
  return Math.round(v * 1e6) / 1e6;
}

export function nextClipId(project: Project): string {
  const used = new Set(project.tracks.flatMap((t) => t.clips.map((c) => c.id)));
  let n = 0;
  while (used.has(`c${n}`)) n += 1;
  return `c${n}`;
}

/**
 * The room a clip added at `at` has on a track: up to the start of the next
 * clip that begins at or after it (Infinity when there is none), or null when
 * `at` is strictly inside a clip, where there is no room at all.
 */
export function roomAt(clips: ProjectClip[], at: number): number | null {
  let room = Infinity;
  for (const c of clips) {
    if (at > c.start && at < c.start + c.duration) return null;
    if (c.start >= at) room = Math.min(room, c.start - at);
  }
  return room;
}

/**
 * The room a clip has on its own track between its neighbours: `lo` is the end
 * of the last clip ending at or before `start`, `hi` the start of the first
 * beginning at or after `end` (Infinity when there is none).
 */
export function gapAround(
  clips: ProjectClip[],
  clipId: string,
  start: number,
  end: number,
  allowOverlap = false
): { lo: number; hi: number } {
  if (allowOverlap) return { lo: 0, hi: Infinity };
  let lo = 0;
  let hi = Infinity;
  for (const o of clips) {
    if (o.id === clipId) continue;
    const oEnd = o.start + o.duration;
    if (oEnd <= start + EPS) lo = Math.max(lo, oEnd);
    else if (o.start >= end - EPS) hi = Math.min(hi, o.start);
  }
  lo = Math.max(0, lo);
  return { lo, hi: Math.max(lo, hi) };
}

export function canSplitClip(
  clip: ProjectClip | null,
  playhead: number
): { ok: true; cut: number } | { ok: false; reason: string } {
  if (!clip) return { ok: false, reason: 'Select a clip first' };
  if (clip.source.type === 'generated') {
    return { ok: false, reason: 'Generated clips expand at render time and cannot be split' };
  }
  const cut = roundMs(playhead);
  const origEnd = clip.start + clip.duration;
  if (
    !Number.isFinite(cut) ||
    cut - clip.start < MIN_CLIP - EPS ||
    origEnd - cut < MIN_CLIP - EPS
  ) {
    return {
      ok: false,
      reason: 'Move the playhead inside this clip (leaving at least 0.05 s on each side)'
    };
  }
  return { ok: true, cut };
}

export function splitClipAt(
  clip: ProjectClip,
  playhead: number,
  newId: string
): { left: ProjectClip; right: ProjectClip } | null {
  const check = canSplitClip(clip, playhead);
  if (!check.ok) return null;
  const cut = check.cut;
  const origEnd = clip.start + clip.duration;
  const rawLeftDur = cut - clip.start;
  const leftDur = Math.abs(rawLeftDur - roundMs(rawLeftDur)) < EPS ? roundMs(rawLeftDur) : rawLeftDur;
  const rightStart = clip.start + leftDur;
  const rightDur = origEnd - rightStart;
  if (leftDur < MIN_CLIP - EPS || rightDur < MIN_CLIP - EPS) return null;

  const left = structuredClone(clip);
  const right = structuredClone(clip);
  left.duration = leftDur;
  right.id = newId;
  right.start = rightStart;
  right.duration = rightDur;

  const frac = leftDur / clip.duration;
  if (left.source.type === 'corpus_clip' || left.source.type === 'media') {
    const src = left.source;
    const rightSrc = right.source as typeof src;
    let mid = round6(src.in + (src.out - src.in) * frac);
    if (mid <= src.in || mid >= src.out) {
      mid = (src.in + src.out) / 2;
      if (mid <= src.in || mid >= src.out) return null;
    }
    const reversed = clip.effects.some((e) => e.type === 'reverse');
    if (reversed) {
      left.source = { ...src, in: mid, out: src.out };
      right.source = { ...rightSrc, in: src.in, out: mid };
    } else {
      left.source = { ...src, in: src.in, out: mid };
      right.source = { ...rightSrc, in: mid, out: src.out };
    }
    if (clip.caption?.words?.length) {
      const lIn = (left.source as { in: number }).in;
      const lOut = (left.source as { out: number }).out;
      const rIn = (right.source as { in: number }).in;
      const rOut = (right.source as { out: number }).out;
      if (left.caption) {
        left.caption.words = clip.caption.words.filter(([, a, b]) => {
          const m = (a + b) / 2;
          return m >= lIn - EPS && m <= lOut + EPS;
        });
      }
      if (right.caption) {
        right.caption.words = clip.caption.words.filter(([, a, b]) => {
          const m = (a + b) / 2;
          return m >= rIn - EPS && m <= rOut + EPS;
        });
      }
    }
  } else if (left.source.type === 'synth' && right.source.type === 'synth') {
    const notes = clip.source.type === 'synth' ? clip.source.notes : [];
    left.source.notes = notes
      .filter((n) => n.start < leftDur)
      .map((n) => ({ ...n, dur: round6(Math.min(n.dur, leftDur - n.start)) }))
      .filter((n) => n.dur > 1e-6);
    right.source.notes = notes
      .filter((n) => n.start + n.dur > leftDur)
      .map((n) => {
        const start = round6(Math.max(0, n.start - leftDur));
        const dur = round6(n.start + n.dur - leftDur - start);
        return { ...n, start, dur };
      })
      .filter((n) => n.dur > 1e-6);
  }

  return { left, right };
}

export function mediaCompatibility(asset: MediaAsset, trackKind: 'video' | 'audio'): string | null {
  if (asset.kind === 'image') {
    return trackKind === 'video' ? 'still images are not yet supported on sequence tracks' : 'images have no audio';
  }
  if (asset.duration === undefined || !Number.isFinite(asset.duration) || asset.duration < MIN_CLIP) {
    return 'asset has no playable duration';
  }
  if (trackKind === 'video') {
    if (asset.kind === 'audio') return 'needs an audio track';
    if (!asset.audio_codec) return 'video track clips require an audio stream';
    return null;
  }
  if (asset.kind === 'video' && !asset.audio_codec) return 'no audio stream';
  return null;
}

export function mediaClipFor(
  asset: MediaAsset,
  trackClips: ProjectClip[],
  playhead: number,
  id: string,
  placement: 'playhead' | 'end'
): ProjectClip | null {
  if (asset.duration === undefined || !Number.isFinite(asset.duration) || asset.duration < MIN_CLIP) {
    return null;
  }
  const assetDur = Math.max(MIN_CLIP, roundMs(asset.duration));
  let start: number;
  let dur: number;
  if (placement === 'playhead') {
    start = Number.isFinite(playhead) ? Math.max(0, roundMs(playhead)) : 0;
    const room = roomAt(trackClips, start);
    if (room === null || room < MIN_CLIP - EPS) return null;
    const clamped = Math.min(assetDur, room);
    const floored = Math.floor(clamped * 1000) / 1000;
    dur = floored >= MIN_CLIP ? floored : clamped;
  } else {
    start = trackClips.reduce((m, c) => Math.max(m, c.start + c.duration), 0);
    dur = assetDur;
  }
  return {
    id,
    start,
    duration: dur,
    source: { type: 'media', asset: asset.id, in: 0, out: dur },
    effects: [],
    label: cleanLabel(asset.name)
  };
}

export function clampSourceSpan(
  inVal: number,
  outVal: number,
  maxDuration?: number
): { in: number; out: number } | null {
  if (!Number.isFinite(inVal) || !Number.isFinite(outVal)) return null;
  const limit =
    maxDuration !== undefined && Number.isFinite(maxDuration) && maxDuration > 0
      ? Math.min(maxDuration, MAX_SPAN)
      : MAX_SPAN;
  const in_ = Math.min(Math.max(0, inVal), Math.max(0, limit - 0.001));
  const out = Math.min(Math.max(in_ + 0.001, outVal), limit);
  if (out <= in_ + 1e-6) return null;
  return { in: round6(in_), out: round6(out) };
}

export function moveEffect(effects: Effect[], index: number, dir: -1 | 1): Effect[] | null {
  const to = index + dir;
  if (index < 0 || index >= effects.length || to < 0 || to >= effects.length) return null;
  const next = effects.slice();
  const tmp = next[to];
  next[to] = next[index];
  next[index] = tmp;
  return next;
}

export function cleanLabel(raw: string): string | undefined {
  const s = raw.replace(/[\u0000-\u001F\u007F-\u009F]/g, '').trim().slice(0, 200).trim();
  return s || undefined;
}

export function cleanCaptionText(raw: string): string | undefined {
  const s = raw.replace(/[\u0000-\u001F\u007F-\u009F]/g, '').trim().slice(0, 400).trim();
  return s || undefined;
}

const NOTE_NAMES = ['C', 'C#', 'D', 'D#', 'E', 'F', 'F#', 'G', 'G#', 'A', 'A#', 'B'];

export function clampMidiPitch(v: number): number {
  if (!Number.isFinite(v)) return 60;
  return Math.min(127, Math.max(0, Math.round(v)));
}

export function clampMidiVelocity(v: number): number {
  if (!Number.isFinite(v)) return 100;
  return Math.min(127, Math.max(1, Math.round(v)));
}

export function midiNoteName(pitch: number): string {
  const p = clampMidiPitch(pitch);
  const octave = Math.floor(p / 12) - 1;
  return `${NOTE_NAMES[p % 12]}${octave}`;
}

export function noteClipFor(
  track: ProjectTrack,
  playhead: number,
  id: string,
  pitch: number,
  duration: number,
  velocity = 100
): ProjectClip {
  const start = Number.isFinite(playhead) ? Math.max(0, roundMs(playhead)) : 0;
  const dur = Number.isFinite(duration) ? Math.max(MIN_CLIP, roundMs(duration)) : 0.25;
  const p = clampMidiPitch(pitch);
  const vel = clampMidiVelocity(velocity);
  const note: ClipNote = { pitch: p, velocity: vel };
  const first = track.clips[0]?.source;
  let source: ClipSource;
  if (first?.type === 'corpus_clip') {
    source = {
      type: 'corpus_clip',
      corpus: first.corpus,
      clip_id: first.clip_id,
      file: first.file,
      word: first.word,
      take: first.take,
      in: first.in,
      out: first.out
    };
  } else if (first?.type === 'synth') {
    source = { type: 'synth', chip: first.chip, notes: [{ start: 0, dur, pitch: p, velocity: vel }] };
  } else {
    source = { type: 'synth', chip: 'nes', notes: [{ start: 0, dur, pitch: p, velocity: vel }] };
  }
  return { id, start, duration: dur, source, effects: [], note };
}
