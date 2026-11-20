import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  MIN_CLIP,
  canSplitClip,
  clampMidiPitch,
  clampMidiVelocity,
  clampSourceSpan,
  cleanCaptionText,
  cleanLabel,
  gapAround,
  mediaClipFor,
  mediaCompatibility,
  midiNoteName,
  moveEffect,
  nextClipId,
  noteClipFor,
  roomAt,
  round6,
  roundMs,
  splitClipAt
} from '../src/lib/studio.ts';

function corpusClip(overrides = {}) {
  return {
    id: 'c0',
    start: 1.0,
    duration: 1.0,
    source: {
      type: 'corpus_clip',
      corpus: 'rosen',
      clip_id: 42,
      file: 'clips/hello.mp4',
      word: 'hello',
      in: 2.0,
      out: 4.0
    },
    effects: [],
    label: 'hello',
    caption: {
      text: 'hello world',
      words: [
        ['hello', 2.1, 2.8],
        ['world', 3.1, 3.9]
      ]
    },
    ...overrides
  };
}

describe('rounding and IDs', () => {
  it('rounds ms and microseconds', () => {
    assert.equal(roundMs(1.23456), 1.235);
    assert.equal(round6(1.2345678), 1.234568);
  });

  it('picks the first free c<n> id across all tracks', () => {
    const project = {
      version: 1,
      name: 'p',
      corpus: 'rosen',
      fps: 30,
      width: 640,
      height: 480,
      captions: false,
      tracks: [
        { id: 'v1', kind: 'video', name: 'V1', mute: false, solo: false, volume: 1, generated: false, clips: [{ id: 'c0' }, { id: 'c2' }] },
        { id: 'a1', kind: 'audio', name: 'A1', mute: false, solo: false, volume: 1, generated: false, clips: [{ id: 'c1' }] }
      ]
    };
    assert.equal(nextClipId(project), 'c3');
  });
});

describe('roomAt and gapAround', () => {
  const clips = [
    { id: 'c0', start: 0, duration: 1 },
    { id: 'c1', start: 2.5, duration: 1 }
  ];

  it('returns null inside a clip and gap to next clip outside', () => {
    assert.equal(roomAt(clips, 0.5), null);
    assert.equal(roomAt(clips, 1.0), 1.5);
    assert.equal(roomAt(clips, 2.5), 0);
    assert.equal(roomAt(clips, 4.0), Infinity);
  });

  it('computes neighbour bounds around a clip and allows overlap when requested', () => {
    const three = [
      { id: 'c0', start: 0, duration: 1 },
      { id: 'c1', start: 1.5, duration: 0.5 },
      { id: 'c2', start: 3.0, duration: 1 }
    ];
    assert.deepEqual(gapAround(three, 'c1', 1.5, 2.0), { lo: 1, hi: 3 });
    assert.deepEqual(gapAround(three, 'c1', 1.5, 2.0, false), { lo: 1, hi: 3 });
    assert.deepEqual(gapAround(three, 'c2', 3.0, 4.0), { lo: 2, hi: Infinity });
    assert.deepEqual(gapAround(three, 'c1', 1.5, 2.0, true), { lo: 0, hi: Infinity });
  });
});

describe('splitClipAt', () => {
  it('refuses missing, generated, outside, and too-close playheads', () => {
    assert.equal(canSplitClip(null, 1).ok, false);
    const gen = {
      id: 'g0',
      start: 0,
      duration: 2,
      source: { type: 'generated', kind: 'ytp', prompt: 'hi', options: {}, seed: '' },
      effects: []
    };
    const genRes = canSplitClip(gen, 1);
    assert.equal(genRes.ok, false);
    assert.match(genRes.reason, /Generated clips/);

    const clip = corpusClip({ start: 1.0, duration: 1.0 });
    assert.equal(canSplitClip(clip, 0.5).ok, false);
    assert.equal(canSplitClip(clip, 1.02).ok, false);
    assert.equal(canSplitClip(clip, 1.98).ok, false);
    assert.equal(canSplitClip(clip, 1.05).ok, true);
    assert.equal(canSplitClip(clip, 1.95).ok, true);
  });

  it('splits a normal clip with zero overlap and partitions source span and caption words', () => {
    const clip = corpusClip();
    const res = splitClipAt(clip, 1.4, 'c1');
    assert.ok(res);
    const { left, right } = res;
    assert.equal(left.id, 'c0');
    assert.equal(right.id, 'c1');
    assert.equal(left.start, 1.0);
    assert.equal(left.duration, 0.4);
    assert.equal(left.start + left.duration, right.start);
    assert.equal(right.start + right.duration, clip.start + clip.duration);

    assert.equal(left.source.in, 2.0);
    assert.equal(left.source.out, 2.8);
    assert.equal(right.source.in, 2.8);
    assert.equal(right.source.out, 4.0);

    assert.deepEqual(left.caption.words, [['hello', 2.1, 2.8]]);
    assert.deepEqual(right.caption.words, [['world', 3.1, 3.9]]);
  });

  it('reverses source split when reverse effect is present', () => {
    const clip = corpusClip({ effects: [{ type: 'reverse' }] });
    const res = splitClipAt(clip, 1.4, 'c1');
    assert.ok(res);
    const { left, right } = res;
    // Left 40% of a reversed [2, 4] clip plays the END of the source [2.8, 4.0]
    assert.equal(left.source.in, 2.8);
    assert.equal(left.source.out, 4.0);
    assert.equal(right.source.in, 2.0);
    assert.equal(right.source.out, 2.8);
    assert.deepEqual(left.caption.words, [['world', 3.1, 3.9]]);
    assert.deepEqual(right.caption.words, [['hello', 2.1, 2.8]]);
  });

  it('splits a synth clip and trims notes across the boundary', () => {
    const synth = {
      id: 's0',
      start: 0,
      duration: 2.0,
      source: {
        type: 'synth',
        chip: 'nes',
        notes: [
          { start: 0.2, dur: 0.5, pitch: 60, velocity: 100 },
          { start: 0.8, dur: 0.6, pitch: 64, velocity: 100 },
          { start: 1.5, dur: 0.4, pitch: 67, velocity: 100 }
        ]
      },
      effects: []
    };
    const res = splitClipAt(synth, 1.0, 's1');
    assert.ok(res);
    assert.deepEqual(res.left.source.notes, [
      { start: 0.2, dur: 0.5, pitch: 60, velocity: 100 },
      { start: 0.8, dur: 0.2, pitch: 64, velocity: 100 }
    ]);
    assert.equal(res.right.source.notes.length, 2);
    assert.ok(Math.abs(res.right.source.notes[0].start - 0) < 1e-9);
    assert.ok(Math.abs(res.right.source.notes[0].dur - 0.4) < 1e-9);
    assert.ok(Math.abs(res.right.source.notes[1].start - 0.5) < 1e-9);
    assert.ok(Math.abs(res.right.source.notes[1].dur - 0.4) < 1e-9);
  });

  it('handles IEEE-754 boundary like 0.1 + 0.05 cleanly', () => {
    const clip = corpusClip({ start: 0.1, duration: 0.1 });
    const res = splitClipAt(clip, 0.15, 'c1');
    assert.ok(res);
    assert.ok(res.left.duration >= MIN_CLIP - 1e-9);
    assert.ok(res.right.duration >= MIN_CLIP - 1e-9);
    assert.equal(res.left.start + res.left.duration, res.right.start);
    assert.ok(res.right.start + res.right.duration <= clip.start + clip.duration + 1e-12);
  });
});

describe('media helpers', () => {
  const baseAsset = {
    id: 'a1b2c3d4e5f6',
    name: 'sample',
    ext: 'mp4',
    kind: 'video',
    bytes: 1234,
    duration: 2.5,
    width: 640,
    height: 480,
    video_codec: 'h264',
    audio_codec: 'aac',
    uploaded_at: '2026-11-20T00:00:00Z'
  };

  it('checks track compatibility matrix', () => {
    assert.equal(mediaCompatibility(baseAsset, 'video'), null);
    assert.equal(mediaCompatibility(baseAsset, 'audio'), null);

    const silentVideo = { ...baseAsset, audio_codec: undefined };
    assert.match(mediaCompatibility(silentVideo, 'video'), /audio stream/);
    assert.match(mediaCompatibility(silentVideo, 'audio'), /no audio/);

    const audio = { ...baseAsset, kind: 'audio', ext: 'wav', video_codec: undefined, width: undefined, height: undefined };
    assert.match(mediaCompatibility(audio, 'video'), /audio track/);
    assert.equal(mediaCompatibility(audio, 'audio'), null);

    const img = { ...baseAsset, kind: 'image', ext: 'png', duration: undefined, audio_codec: undefined };
    assert.match(mediaCompatibility(img, 'video'), /still images/);
    assert.match(mediaCompatibility(img, 'audio'), /no audio/);

    const tiny = { ...baseAsset, duration: 0.01 };
    assert.match(mediaCompatibility(tiny, 'video'), /no playable duration/);
  });

  it('places media clip at playhead clamped to room or at track end', () => {
    const existing = [{ id: 'c0', start: 0, duration: 1 }, { id: 'c1', start: 2.0, duration: 1 }];
    assert.equal(mediaClipFor(baseAsset, existing, 0.5, 'c2', 'playhead'), null);

    const atPlayhead = mediaClipFor(baseAsset, existing, 1.2, 'c2', 'playhead');
    assert.ok(atPlayhead);
    assert.equal(atPlayhead.start, 1.2);
    assert.equal(atPlayhead.duration, 0.8);
    assert.deepEqual(atPlayhead.source, { type: 'media', asset: baseAsset.id, in: 0, out: 0.8 });

    const atEnd = mediaClipFor(baseAsset, existing, 0.5, 'c2', 'end');
    assert.ok(atEnd);
    assert.equal(atEnd.start, 3.0);
    assert.equal(atEnd.duration, 2.5);
    assert.deepEqual(atEnd.source, { type: 'media', asset: baseAsset.id, in: 0, out: 2.5 });
  });
});

describe('clampSourceSpan, moveEffect, and clean helpers', () => {
  it('clamps source spans safely', () => {
    assert.equal(clampSourceSpan(Number.NaN, 1), null);
    assert.deepEqual(clampSourceSpan(-1, 5, 3), { in: 0, out: 3 });
    assert.deepEqual(clampSourceSpan(4, 4.5, 3), { in: 2.999, out: 3 });
    assert.deepEqual(clampSourceSpan(1.5, 1.0), { in: 1.5, out: 1.501 });
  });

  it('reorders effects within bounds', () => {
    const fx = [{ type: 'reverse' }, { type: 'mirror' }, { type: 'stutter' }];
    assert.equal(moveEffect(fx, 0, -1), null);
    assert.equal(moveEffect(fx, 2, 1), null);
    const up = moveEffect(fx, 1, -1);
    assert.deepEqual(up.map((e) => e.type), ['mirror', 'reverse', 'stutter']);
    const down = moveEffect(fx, 1, 1);
    assert.deepEqual(down.map((e) => e.type), ['reverse', 'stutter', 'mirror']);
  });

  it('cleans labels and captions', () => {
    assert.equal(cleanLabel('   '), undefined);
    assert.equal(cleanLabel('  hi\x00there '), 'hithere');
    assert.equal(cleanLabel('a'.repeat(250)).length, 200);
    assert.equal(cleanCaptionText('   '), undefined);
    assert.equal(cleanCaptionText('b'.repeat(450)).length, 400);
  });
});

describe('YTPMV note helpers', () => {
  it('clamps MIDI pitch and velocity', () => {
    assert.equal(clampMidiPitch(60.4), 60);
    assert.equal(clampMidiPitch(-5), 0);
    assert.equal(clampMidiPitch(200), 127);
    assert.equal(clampMidiPitch(Number.NaN), 60);

    assert.equal(clampMidiVelocity(80.6), 81);
    assert.equal(clampMidiVelocity(0), 1);
    assert.equal(clampMidiVelocity(999), 127);
    assert.equal(clampMidiVelocity(Number.POSITIVE_INFINITY), 100);
  });

  it('formats MIDI note names with clamping', () => {
    assert.equal(midiNoteName(0), 'C-1');
    assert.equal(midiNoteName(60), 'C4');
    assert.equal(midiNoteName(61), 'C#4');
    assert.equal(midiNoteName(69), 'A4');
    assert.equal(midiNoteName(127), 'G9');
    assert.equal(midiNoteName(-10), 'C-1');
    assert.equal(midiNoteName(999), 'G9');
    assert.equal(midiNoteName(Number.NaN), 'C4');
  });

  it('builds a note clip inheriting corpus source on corpus song tracks', () => {
    const track = {
      id: 'a1',
      kind: 'audio',
      name: 'Lead',
      mute: false,
      solo: false,
      volume: 1,
      generated: true,
      clips: [corpusClip({ id: 'c0', start: 0, duration: 0.5 })]
    };
    const c = noteClipFor(track, 1.2345, 'c5', 64, 0.4, 96);
    assert.equal(c.id, 'c5');
    assert.equal(c.start, 1.235);
    assert.equal(c.duration, 0.4);
    assert.deepEqual(c.note, { pitch: 64, velocity: 96 });
    assert.deepEqual(c.source, {
      type: 'corpus_clip',
      corpus: 'rosen',
      clip_id: 42,
      file: 'clips/hello.mp4',
      word: 'hello',
      take: undefined,
      in: 2.0,
      out: 4.0
    });
  });

  it('builds a synth note clip on empty or synth tracks', () => {
    const emptyTrack = {
      id: 'a2',
      kind: 'audio',
      name: 'Empty',
      mute: false,
      solo: false,
      volume: 1,
      generated: true,
      clips: []
    };
    const fromEmpty = noteClipFor(emptyTrack, -2, 'c6', 69, 0.01);
    assert.equal(fromEmpty.start, 0);
    assert.equal(fromEmpty.duration, MIN_CLIP);
    assert.deepEqual(fromEmpty.note, { pitch: 69, velocity: 100 });
    assert.deepEqual(fromEmpty.source, {
      type: 'synth',
      chip: 'nes',
      notes: [{ start: 0, dur: MIN_CLIP, pitch: 69, velocity: 100 }]
    });

    const synthTrack = {
      id: 'a3',
      kind: 'audio',
      name: 'Bass',
      mute: false,
      solo: false,
      volume: 1,
      generated: true,
      clips: [
        {
          id: 's0',
          start: 0,
          duration: 0.5,
          source: { type: 'synth', chip: 'gb', notes: [{ start: 0, dur: 0.5, pitch: 48, velocity: 100 }] },
          effects: []
        }
      ]
    };
    const fromSynth = noteClipFor(synthTrack, 0.5, 'c7', 52, 0.3, 110);
    assert.deepEqual(fromSynth.note, { pitch: 52, velocity: 110 });
    assert.deepEqual(fromSynth.source, {
      type: 'synth',
      chip: 'gb',
      notes: [{ start: 0, dur: 0.3, pitch: 52, velocity: 110 }]
    });
  });
});
