<script lang="ts">
  import { onDestroy } from 'svelte';
  import { clipLabel, hasPicture, type ClipNote, type Effect, type Place, type ProjectClip } from '#lib/project.ts';
  import {
    clampMidiPitch,
    clampMidiVelocity,
    clampSourceSpan,
    cleanCaptionText,
    cleanLabel,
    midiNoteName,
    moveEffect
  } from '#lib/studio.ts';
  import type { MediaAsset } from '#lib/types.ts';

  // Effects of the selected clip (crates/ytp-core/src/timeline.rs, `Effect`).
  // The panel never invents a name the server would reject: the glitch list is
  // the renderer's vocabulary (crates/ytp-media/src/glitch.rs), and glitch
  // names already on the clip stay editable only through their own row.
  let {
    clip,
    editable = true,
    trackGenerated = false,
    corpora = [],
    projectCorpus = '',
    captionsOn = false,
    mediaAsset = null,
    canPasteEffects = false,
    onchange,
    onplace,
    ongenerated,
    onlabel,
    oncaption,
    onsourcespan,
    onnote,
    oncopyeffects,
    onpasteeffects
  }: {
    clip: ProjectClip;
    editable?: boolean;
    trackGenerated?: boolean;
    corpora?: string[];
    projectCorpus?: string;
    captionsOn?: boolean;
    mediaAsset?: MediaAsset | null;
    canPasteEffects?: boolean;
    onchange: (effects: Effect[]) => void;
    /** Sets or clears the clip's picture box; omitted = the block is read-only-ish. */
    onplace?: (place: Place | undefined) => void;
    /** Sets a generated clip's prompt, seed or corpus; omitted = the block is read-only-ish. */
    ongenerated?: (field: 'prompt' | 'seed' | 'corpus', value: string) => void;
    /** Sets or clears the clip's label. */
    onlabel?: (label: string | undefined) => void;
    /** Sets or clears the clip's caption text. */
    oncaption?: (text: string | undefined) => void;
    /** Sets the source in/out span (seconds) for media or corpus clips. */
    onsourcespan?: (in_: number, out: number) => void;
    /** Sets the clip's YTPMV note pitch and velocity. */
    onnote?: (note: ClipNote) => void;
    /** Copies the clip's current effects into a parent clipboard. */
    oncopyeffects?: (effects: Effect[]) => void;
    /** Pastes effects from the parent clipboard onto this clip. */
    onpasteeffects?: () => void;
  } = $props();

  type Numeric = 'speed' | 'stretch' | 'pitch' | 'volume' | 'fade_in' | 'fade_out' | 'pause';

  const NUMERIC: Record<
    Numeric,
    { name: string; unit: string; min: number; max: number; sMin: number; sMax: number; step: number; add: number; def: number }
  > = {
    speed: { name: 'speed', unit: 'x', min: 0.1, max: 10, sMin: 0.25, sMax: 4, step: 0.05, add: 2, def: 1 },
    stretch: { name: 'stretch', unit: 'x', min: 0.1, max: 16, sMin: 0.25, sMax: 4, step: 0.05, add: 2, def: 1 },
    pitch: { name: 'pitch', unit: 'semitones', min: -48, max: 48, sMin: -24, sMax: 24, step: 1, add: 12, def: 0 },
    volume: { name: 'volume', unit: 'dB', min: -80, max: 40, sMin: -36, sMax: 24, step: 1, add: -6, def: 0 },
    fade_in: { name: 'fade in', unit: 's', min: 0, max: 60, sMin: 0, sMax: 5, step: 0.05, add: 0.5, def: 0 },
    fade_out: { name: 'fade out', unit: 's', min: 0, max: 60, sMin: 0, sMax: 5, step: 0.05, add: 0.5, def: 0 },
    pause: { name: 'pause', unit: 's', min: 0, max: 60, sMin: 0, sMax: 5, step: 0.05, add: 0.5, def: 0 }
  };

  const GLITCHES = ['shake', 'punch', 'spin', 'rainbow', 'invert', 'strobe', 'crunch', 'fringe', 'earrape', 'wobble', 'cave'];

  const FLAGS: { type: 'reverse' | 'stutter' | 'mirror' | 'subword'; label: string }[] = [
    { type: 'reverse', label: 'reverse' },
    { type: 'stutter', label: 'stutter' },
    { type: 'mirror', label: 'flip' },
    { type: 'subword', label: 'subword' }
  ];

  const YTP_PRESETS: { name: string; effects: Effect[] }[] = [
    {
      name: 'Earrape',
      effects: [
        { type: 'volume', db: 18 },
        { type: 'glitch', name: 'earrape' },
        { type: 'glitch', name: 'crunch' }
      ]
    },
    {
      name: 'Chipmunk',
      effects: [
        { type: 'speed', factor: 1.5 },
        { type: 'pitch', semitones: 8 }
      ]
    },
    {
      name: 'Slow & Deep',
      effects: [
        { type: 'speed', factor: 0.65 },
        { type: 'pitch', semitones: -7 }
      ]
    },
    {
      name: 'Reverse Stutter',
      effects: [{ type: 'reverse' }, { type: 'stutter' }]
    },
    {
      name: 'Chaos Glitch',
      effects: [
        { type: 'glitch', name: 'shake' },
        { type: 'glitch', name: 'rainbow' },
        { type: 'glitch', name: 'invert' },
        { type: 'glitch', name: 'wobble' }
      ]
    }
  ];

  // Fixed boxes only: every value is a frame fraction in 0..=1 with w, h > 0,
  // x + w <= 1 and y + h <= 1, so picking one can never fail the server's
  // `Place::check` (crates/ytp-core/src/timeline.rs). No free numbers.
  const PRESETS: { key: string; label: string; place?: Place }[] = [
    { key: 'default', label: 'default' },
    { key: 'top-left', label: '↖ top left', place: { x: 0, y: 0, w: 0.5, h: 0.5 } },
    { key: 'top-right', label: '↗ top right', place: { x: 0.5, y: 0, w: 0.5, h: 0.5 } },
    { key: 'bottom-left', label: '↙ bottom left', place: { x: 0, y: 0.5, w: 0.5, h: 0.5 } },
    { key: 'bottom-right', label: '↘ bottom right', place: { x: 0.5, y: 0.5, w: 0.5, h: 0.5 } },
    { key: 'top', label: 'top strip', place: { x: 0, y: 0, w: 1, h: 0.5 } },
    { key: 'bottom', label: 'bottom strip', place: { x: 0, y: 0.5, w: 1, h: 0.5 } },
    { key: 'left', label: 'left strip', place: { x: 0, y: 0, w: 0.5, h: 1 } },
    { key: 'right', label: 'right strip', place: { x: 0.5, y: 0, w: 0.5, h: 1 } },
    { key: 'full', label: 'full', place: { x: 0, y: 0, w: 1, h: 1 } }
  ];

  const samePlace = (a: Place | undefined, b: Place | undefined) =>
    !a || !b
      ? !a && !b
      : (['x', 'y', 'w', 'h'] as const).every((k) => Math.abs(a[k] - b[k]) < 1e-9);

  // The preset the clip is on, or '' for a box that came from elsewhere.
  const placed = $derived(PRESETS.find((p) => samePlace(p.place, clip.place))?.key ?? '');

  function usePlace(p: { place?: Place }) {
    if (!editable || !onplace || samePlace(p.place, clip.place)) return;
    warn = '';
    onplace(p.place);
  }

  let warn = $state('');
  let labelDraft = $state('');
  let captionDraft = $state('');
  let inDraft = $state('');
  let outDraft = $state('');
  let pitchDraft = $state<string | number>('');
  let velDraft = $state(100);

  // Local live slider drafts & debounce timers for numeric effects.
  let sliderDrafts = $state<Record<number, number>>({});
  const debounceTimers = new Map<number, ReturnType<typeof setTimeout>>();

  // Per-clip bypassed effects so users can A/B without losing values.
  type BypassedItem = { id: number; effect: Effect; origIndex: number };
  let bypassed = $state<BypassedItem[]>([]);
  let nextBypassId = 1;

  function clearSliderTimers() {
    for (const t of debounceTimers.values()) clearTimeout(t);
    debounceTimers.clear();
  }

  onDestroy(clearSliderTimers);

  const hasNote = $derived(clip.note !== undefined || clip.source.type === 'synth' || trackGenerated);
  const currentNote = $derived.by<ClipNote>(() => {
    if (clip.note) return clip.note;
    if (clip.source.type === 'synth' && clip.source.notes[0]) {
      return { pitch: clip.source.notes[0].pitch, velocity: clip.source.notes[0].velocity };
    }
    return { pitch: 60, velocity: 100 };
  });

  // A different clip starts with a clean warning line, bypass list, and slider drafts.
  $effect(() => {
    clip.id;
    warn = '';
    bypassed = [];
    sliderDrafts = {};
    clearSliderTimers();
  });

  // Clear stale slider drafts when effects list changes externally.
  $effect(() => {
    clip.effects;
    sliderDrafts = {};
  });

  // Keep clip metadata/source drafts in sync with external updates (undo, redo, split).
  $effect(() => {
    labelDraft = clip.label ?? '';
    captionDraft = clip.caption?.text ?? '';
    if (clip.source.type === 'media' || clip.source.type === 'corpus_clip') {
      inDraft = clip.source.in.toFixed(3);
      outDraft = clip.source.out.toFixed(3);
    }
    if (hasNote) {
      pitchDraft = String(currentNote.pitch);
      velDraft = currentNote.velocity;
    }
  });

  const corpusOptions = $derived.by(() => {
    const list = corpora.slice();
    if (clip.source.type === 'generated' && clip.source.corpus && !list.includes(clip.source.corpus)) {
      list.push(clip.source.corpus);
    }
    return list;
  });

  const addable = $derived.by(() => {
    const allEffects = [...clip.effects, ...bypassed.map((b) => b.effect)];
    const types = new Set(allEffects.map((e) => e.type));
    const present = new Set(allEffects.filter((e) => e.type === 'glitch').map((e) => (e as { name: string }).name));
    return {
      numbers: (Object.keys(NUMERIC) as Numeric[]).filter((k) => !types.has(k)),
      flags: FLAGS.filter((f) => !types.has(f.type)),
      glitches: GLITCHES.filter((n) => !present.has(n))
    };
  });

  const empty = $derived(addable.numbers.length + addable.flags.length + addable.glitches.length === 0);

  const fmt = (v: number) => (Number.isInteger(v) ? String(v) : String(Math.round(v * 100) / 100));

  function isNumeric(t: Effect['type']): t is Numeric {
    return Object.prototype.hasOwnProperty.call(NUMERIC, t);
  }

  function numeric(e: Effect) {
    return isNumeric(e.type) ? NUMERIC[e.type] : null;
  }

  function value(e: Effect): number {
    switch (e.type) {
      case 'speed':
        return e.factor;
      case 'stretch':
        return e.factor;
      case 'pitch':
        return e.semitones;
      case 'volume':
        return e.db;
      case 'fade_in':
      case 'fade_out':
      case 'pause':
        return e.seconds;
      default:
        return 0;
    }
  }

  function withValue(e: Effect, v: number): Effect {
    switch (e.type) {
      case 'speed':
        return { type: 'speed', factor: v };
      case 'stretch':
        return { type: 'stretch', factor: v };
      case 'pitch':
        return { type: 'pitch', semitones: v };
      case 'volume':
        return { type: 'volume', db: v };
      case 'fade_in':
        return { type: 'fade_in', seconds: v };
      case 'fade_out':
        return { type: 'fade_out', seconds: v };
      case 'pause':
        return { type: 'pause', seconds: v };
      default:
        return e;
    }
  }

  function blank(k: Numeric): Effect {
    const v = NUMERIC[k].add;
    switch (k) {
      case 'speed':
        return { type: 'speed', factor: v };
      case 'stretch':
        return { type: 'stretch', factor: v };
      case 'pitch':
        return { type: 'pitch', semitones: v };
      case 'volume':
        return { type: 'volume', db: v };
      case 'fade_in':
        return { type: 'fade_in', seconds: v };
      case 'fade_out':
        return { type: 'fade_out', seconds: v };
      case 'pause':
        return { type: 'pause', seconds: v };
    }
  }

  function label(e: Effect): string {
    switch (e.type) {
      case 'mirror':
        return 'flip';
      case 'glitch':
        return `glitch ${e.name}`;
      case 'fade_in':
        return 'fade in';
      case 'fade_out':
        return 'fade out';
      default:
        return e.type;
    }
  }

  function effectKey(e: Effect): string {
    return e.type === 'glitch' ? `glitch:${e.name}` : e.type;
  }

  function commitNumeric(index: number, raw: number) {
    if (!editable) return;
    const e = clip.effects[index];
    const n = e ? numeric(e) : null;
    if (!e || !n) return;
    const clamped = Math.min(n.max, Math.max(n.min, Math.round(raw * 1000) / 1000));
    warn = '';
    if (clamped === value(e)) return;
    const next = clip.effects.slice();
    next[index] = withValue(e, clamped);
    onchange(next);
  }

  function onSliderInput(index: number, raw: string) {
    if (!editable) return;
    const parsed = Number(raw);
    if (!Number.isFinite(parsed)) return;
    sliderDrafts = { ...sliderDrafts, [index]: parsed };
    const existing = debounceTimers.get(index);
    if (existing) clearTimeout(existing);
    debounceTimers.set(
      index,
      setTimeout(() => {
        debounceTimers.delete(index);
        commitNumeric(index, parsed);
      }, 120)
    );
  }

  function onSliderCommit(index: number, raw: string) {
    const existing = debounceTimers.get(index);
    if (existing) {
      clearTimeout(existing);
      debounceTimers.delete(index);
    }
    const parsed = Number(raw);
    if (!Number.isFinite(parsed)) return;
    commitNumeric(index, parsed);
  }

  function resetNumeric(index: number) {
    const e = clip.effects[index];
    const n = e ? numeric(e) : null;
    if (!e || !n) return;
    const existing = debounceTimers.get(index);
    if (existing) {
      clearTimeout(existing);
      debounceTimers.delete(index);
    }
    sliderDrafts = { ...sliderDrafts, [index]: n.def };
    commitNumeric(index, n.def);
  }

  function add(e: Effect) {
    if (!editable) return;
    warn = '';
    onchange([...clip.effects, e]);
  }

  function applyPreset(presetEffects: Effect[]) {
    if (!editable) return;
    warn = '';
    const next = clip.effects.slice();
    const presetKeys = new Set(presetEffects.map(effectKey));
    bypassed = bypassed.filter((b) => !presetKeys.has(effectKey(b.effect)));
    for (const pe of presetEffects) {
      const k = effectKey(pe);
      const idx = next.findIndex((e) => effectKey(e) === k);
      if (idx >= 0) next[idx] = { ...pe };
      else next.push({ ...pe });
    }
    onchange(next);
  }

  function bypassEffect(index: number) {
    if (!editable) return;
    const e = clip.effects[index];
    if (!e) return;
    warn = '';
    clearSliderTimers();
    bypassed = [...bypassed, { id: nextBypassId++, effect: { ...e }, origIndex: index }];
    const next = clip.effects.slice();
    next.splice(index, 1);
    onchange(next);
  }

  function restoreEffect(id: number) {
    if (!editable) return;
    const item = bypassed.find((b) => b.id === id);
    if (!item) return;
    warn = '';
    bypassed = bypassed.filter((b) => b.id !== id);
    const next = clip.effects.slice();
    const pos = Math.min(item.origIndex, next.length);
    next.splice(pos, 0, item.effect);
    onchange(next);
  }

  function removeBypassed(id: number) {
    if (!editable) return;
    bypassed = bypassed.filter((b) => b.id !== id);
  }

  function remove(index: number) {
    if (!editable) return;
    warn = '';
    clearSliderTimers();
    const next = clip.effects.slice();
    next.splice(index, 1);
    onchange(next);
  }

  function reorder(index: number, dir: -1 | 1) {
    if (!editable) return;
    const next = moveEffect(clip.effects, index, dir);
    if (!next) return;
    warn = '';
    onchange(next);
  }

  function commitLabel() {
    if (!editable || !onlabel) return;
    warn = '';
    const cleaned = cleanLabel(labelDraft);
    labelDraft = cleaned ?? '';
    if (cleaned !== (clip.label || undefined)) onlabel(cleaned);
  }

  function clearLabel() {
    if (!editable || !onlabel) return;
    warn = '';
    labelDraft = '';
    if (clip.label !== undefined) onlabel(undefined);
  }

  function commitCaption() {
    if (!editable || !oncaption) return;
    warn = '';
    const cleaned = cleanCaptionText(captionDraft);
    captionDraft = cleaned ?? '';
    if (cleaned !== (clip.caption?.text || undefined)) oncaption(cleaned);
  }

  function clearCaption() {
    if (!editable || !oncaption) return;
    warn = '';
    captionDraft = '';
    if (clip.caption !== undefined) oncaption(undefined);
  }

  function commitSourceSpan() {
    if (!editable || !onsourcespan) return;
    const s = clip.source;
    if (s.type !== 'media' && s.type !== 'corpus_clip') return;
    const inNum = Number(inDraft);
    const outNum = Number(outDraft);
    const maxDur = s.type === 'media' ? mediaAsset?.duration : undefined;
    const span = clampSourceSpan(inNum, outNum, maxDur);
    if (!span) {
      warn = 'source in/out must be valid numbers with in < out';
      inDraft = s.in.toFixed(3);
      outDraft = s.out.toFixed(3);
      return;
    }
    warn =
      Math.abs(span.in - inNum) > 1e-6 || Math.abs(span.out - outNum) > 1e-6
        ? `source span clamped to ${span.in.toFixed(3)} – ${span.out.toFixed(3)} s`
        : '';
    inDraft = span.in.toFixed(3);
    outDraft = span.out.toFixed(3);
    if (Math.abs(span.in - s.in) > 1e-6 || Math.abs(span.out - s.out) > 1e-6) {
      onsourcespan(span.in, span.out);
    }
  }

  function sourceSummary(): string {
    const s = clip.source;
    if (s.type === 'media') {
      if (!mediaAsset) return `asset ${s.asset}`;
      const bits: string[] = [mediaAsset.name];
      if (mediaAsset.duration !== undefined) bits.push(`${mediaAsset.duration.toFixed(1)} s`);
      if (mediaAsset.width && mediaAsset.height) bits.push(`${mediaAsset.width}×${mediaAsset.height}`);
      const codecs = [mediaAsset.video_codec, mediaAsset.audio_codec].filter(Boolean).join(' + ');
      if (codecs) bits.push(codecs);
      return bits.join(', ');
    }
    if (s.type === 'corpus_clip') {
      return [s.corpus, s.word ?? s.file ?? (s.clip_id !== undefined ? `clip ${s.clip_id}` : '')].filter(Boolean).join(' · ');
    }
    return '';
  }

  // The server's limits for a generated clip (crates/ytp-core/src/timeline.rs):
  // a prompt of at most 4000 characters, and a seed of at most 64 bytes with no
  // control characters. The prompt's maxlength is in code units, the seed's is
  // trimmed by bytes; anything trimmed is written back so the field shows what
  // will be saved.
  function generated(field: 'prompt' | 'seed', raw: string, el: HTMLInputElement | HTMLTextAreaElement) {
    if (!editable || !ongenerated) return;
    const source = clip.source;
    if (source.type !== 'generated') return;
    const val = field === 'prompt' ? raw.slice(0, 4000) : seed(raw);
    if (val !== raw) el.value = val;
    if (val !== source[field]) ongenerated(field, val);
  }

  function seed(raw: string): string {
    let s = raw.replace(/[\u0000-\u001F\u007F-\u009F]/g, '');
    while (new TextEncoder().encode(s).length > 64) s = [...s].slice(0, -1).join('');
    return s;
  }

  function transpose(delta: number) {
    if (!editable || !onnote) return;
    warn = '';
    const pitch = clampMidiPitch(currentNote.pitch + delta);
    if (pitch === currentNote.pitch) return;
    onnote({ pitch, velocity: currentNote.velocity });
  }

  function commitPitch() {
    if (!editable || !onnote) return;
    const raw = pitchDraft == null ? '' : String(pitchDraft).trim();
    const parsed = Number(raw);
    if (raw === '' || !Number.isFinite(parsed)) {
      warn = `MIDI pitch accepts 0 to 127; “${raw}” is not a number, so ${currentNote.pitch} was kept.`;
      pitchDraft = String(currentNote.pitch);
      return;
    }
    const pitch = clampMidiPitch(parsed);
    warn = pitch === Math.round(parsed) ? '' : `MIDI pitch accepts 0 to 127; ${parsed} was clamped to ${pitch}.`;
    pitchDraft = String(pitch);
    if (pitch !== currentNote.pitch) {
      onnote({ pitch, velocity: currentNote.velocity });
    }
  }

  function previewVelocity(raw: string) {
    velDraft = clampMidiVelocity(Number(raw));
  }

  function commitVelocity(raw: string) {
    if (!editable || !onnote) return;
    warn = '';
    const velocity = clampMidiVelocity(Number(raw));
    velDraft = velocity;
    if (velocity !== currentNote.velocity) {
      onnote({ pitch: currentNote.pitch, velocity });
    }
  }
</script>

<section class="card effects" aria-label="Effects of the selected clip">
  <div class="head">
    <span class="section-label">effects</span>
    <b class="clip">{clipLabel(clip)}</b>
    <span class="count">{clip.effects.length ? `${clip.effects.length} applied` : 'none yet'}</span>
    {#if bypassed.length}<span class="count">{bypassed.length} bypassed</span>{/if}
    {#if !editable}<span class="count">read-only</span>{/if}
    {#if oncopyeffects || onpasteeffects}
      <span class="fx-clip-btns">
        {#if oncopyeffects}
          <button
            type="button"
            class="fx-btn"
            disabled={clip.effects.length === 0}
            title="Copy this clip's effects"
            onclick={() => oncopyeffects?.(clip.effects.map((e) => ({ ...e })))}
          >Copy FX</button>
        {/if}
        {#if onpasteeffects}
          <button
            type="button"
            class="fx-btn"
            disabled={!editable || !canPasteEffects}
            title="Paste copied effects onto this clip"
            onclick={() => onpasteeffects?.()}
          >Paste FX</button>
        {/if}
      </span>
    {/if}
  </div>

  {#if warn}
    <p class="warn" role="alert">{warn}</p>
  {/if}

  {#if editable}
    <div class="presets-bar">
      <span class="glabel">ytp presets</span>
      <div class="chips">
        {#each YTP_PRESETS as p (p.name)}
          <button type="button" class="chip preset" onclick={() => applyPreset(p.effects)}>{p.name}</button>
        {/each}
      </div>
    </div>
  {/if}

  {#if hasNote}
    <div class="place">
      <div class="group">
        <span class="glabel">note</span>
        <div class="cap-col">
          <div class="note-edit">
            <span class="note-pill">{midiNoteName(currentNote.pitch)} · MIDI {currentNote.pitch}</span>
            <div class="chips">
              {#each [-12, -1, 1, 12] as delta (delta)}
                <button
                  type="button"
                  class="chip"
                  disabled={!editable || !onnote}
                  onclick={() => transpose(delta)}
                >{delta > 0 ? `+${delta}` : delta}</button>
              {/each}
            </div>
          </div>
          <div class="note-edit">
            <label class="note-field">pitch
              <input
                type="number"
                min="0"
                max="127"
                step="1"
                bind:value={pitchDraft}
                disabled={!editable || !onnote}
                aria-label="MIDI pitch, 0 to 127"
                onblur={commitPitch}
                onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); commitPitch(); } }}
              />
            </label>
            <button type="button" disabled={!editable || !onnote} onclick={commitPitch}>set</button>
            <label class="note-vel">vel {velDraft}
              <input
                type="range"
                min="1"
                max="127"
                step="1"
                value={velDraft}
                disabled={!editable || !onnote}
                aria-label="MIDI velocity"
                oninput={(ev) => previewVelocity(ev.currentTarget.value)}
                onchange={(ev) => commitVelocity(ev.currentTarget.value)}
              />
            </label>
          </div>
        </div>
      </div>
    </div>
  {/if}

  {#if onlabel || (hasPicture(clip) && oncaption) || ((clip.source.type === 'media' || clip.source.type === 'corpus_clip') && onsourcespan)}
    <div class="place">
      {#if onlabel}
        <div class="group">
          <span class="glabel">label</span>
          <div class="inline-edit">
            <input type="text" maxlength="200" bind:value={labelDraft} disabled={!editable}
                   aria-label="Clip label" placeholder="optional timeline label"
                   onblur={commitLabel}
                   onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); commitLabel(); } }} />
            <button type="button" disabled={!editable} onclick={commitLabel}>set</button>
            {#if clip.label}
              <button type="button" disabled={!editable} onclick={clearLabel}>clear</button>
            {/if}
          </div>
        </div>
      {/if}
      {#if hasPicture(clip) && oncaption}
        <div class="group">
          <span class="glabel">caption</span>
          <div class="cap-col">
            <div class="inline-edit">
              <input type="text" maxlength="400" bind:value={captionDraft} disabled={!editable}
                     aria-label="Clip caption" placeholder="words burned into this clip"
                     onblur={commitCaption}
                     onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); commitCaption(); } }} />
              <button type="button" disabled={!editable} onclick={commitCaption}>set</button>
              {#if clip.caption?.text}
                <button type="button" disabled={!editable} onclick={clearCaption}>clear</button>
              {/if}
            </div>
            {#if !captionsOn}
              <p class="hint">project captions are off — enable captions in the toolbar to burn them into renders</p>
            {/if}
          </div>
        </div>
      {/if}
      {#if (clip.source.type === 'media' || clip.source.type === 'corpus_clip') && onsourcespan}
        <div class="group">
          <span class="glabel">source</span>
          <div class="cap-col">
            <span class="src-info">{sourceSummary()}</span>
            <div class="span-edit">
              <label>in
                <input type="number" min="0" step="0.01" bind:value={inDraft} disabled={!editable}
                       aria-label="Source in, seconds"
                       onblur={commitSourceSpan}
                       onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); commitSourceSpan(); } }} />
              </label>
              <label>out
                <input type="number" min="0" step="0.01" bind:value={outDraft} disabled={!editable}
                       aria-label="Source out, seconds"
                       onblur={commitSourceSpan}
                       onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); commitSourceSpan(); } }} />
              </label>
              <button type="button" disabled={!editable} onclick={commitSourceSpan}>set</button>
            </div>
          </div>
        </div>
      {/if}
    </div>
  {/if}

  {#if clip.source.type === 'generated'}
    {@const g = clip.source}
    <div class="place">
      <div class="group">
        <span class="glabel">prompt</span>
        <textarea rows="3" maxlength="4000" disabled={!editable || !ongenerated}
                  aria-label="Prompt of the generated clip" placeholder="what this clip should say"
                  value={g.prompt}
                  onchange={(ev) => generated('prompt', ev.currentTarget.value, ev.currentTarget)}></textarea>
      </div>
      <div class="group">
        <span class="glabel">seed</span>
        <input type="text" maxlength="64" disabled={!editable || !ongenerated}
               aria-label="Seed of the generated clip" placeholder="empty = a new seed each time"
               value={g.seed}
               onchange={(ev) => generated('seed', ev.currentTarget.value, ev.currentTarget)} />
      </div>
      <div class="group">
        <span class="glabel">corpus</span>
        <select disabled={!editable || !ongenerated}
                aria-label="Corpus of the generated clip"
                value={g.corpus ?? ''}
                onchange={(ev) => ongenerated?.('corpus', ev.currentTarget.value)}>
          <option value="">project default ({projectCorpus || 'none'})</option>
          {#each corpusOptions as c (c)}
            <option value={c}>{c}</option>
          {/each}
        </select>
      </div>
      <p class="hint">the length is decided when it renders; later clips shift to fit</p>
      <p class="hint">renders from the project's corpus unless a corpus is set</p>
    </div>
  {/if}

  {#if clip.effects.length || bypassed.length}
    <ul class="rows">
      {#each clip.effects as e, i (i)}
        {@const n = numeric(e)}
        {@const cur = sliderDrafts[i] ?? value(e)}
        <li class="row">
          <span class="name">{label(e)}</span>
          {#if n}
            <span class="value">{fmt(cur)} <em>{n.unit}</em></span>
            <span class="slider-cell">
              <input
                type="range"
                min={Math.min(n.sMin, cur)}
                max={Math.max(n.sMax, cur)}
                step={n.step}
                value={cur}
                disabled={!editable}
                aria-label="{n.name}, {n.sMin} to {n.sMax} {n.unit}"
                oninput={(ev) => onSliderInput(i, ev.currentTarget.value)}
                onchange={(ev) => onSliderCommit(i, ev.currentTarget.value)}
              />
              <button
                type="button"
                class="reset-btn"
                disabled={!editable || cur === n.def}
                title="Reset {n.name} to {n.def} {n.unit}"
                aria-label="Reset {n.name} to default"
                onclick={() => resetNumeric(i)}
              >↺</button>
            </span>
          {:else}
            <span class="value flag">no parameter</span>
            <span></span>
          {/if}
          <span class="row-actions">
            <button
              type="button"
              class="bypass-btn active"
              disabled={!editable}
              aria-pressed="false"
              title="Bypass {label(e)}"
              aria-label="Bypass {label(e)}"
              onclick={() => bypassEffect(i)}
            >⏻</button>
            <button type="button" disabled={!editable || i === 0} onclick={() => reorder(i, -1)} aria-label="Move {label(e)} up" title="Move effect up">↑</button>
            <button type="button" disabled={!editable || i === clip.effects.length - 1} onclick={() => reorder(i, 1)} aria-label="Move {label(e)} down" title="Move effect down">↓</button>
            <button type="button" class="remove" disabled={!editable} onclick={() => remove(i)} aria-label="Remove {label(e)}">remove</button>
          </span>
        </li>
      {/each}
      {#each bypassed as b (b.id)}
        {@const n = numeric(b.effect)}
        <li class="row bypassed">
          <span class="name">{label(b.effect)}</span>
          {#if n}
            <span class="value">{fmt(value(b.effect))} <em>{n.unit}</em></span>
            <span class="slider-cell">
              <input
                type="range"
                min={Math.min(n.sMin, value(b.effect))}
                max={Math.max(n.sMax, value(b.effect))}
                step={n.step}
                value={value(b.effect)}
                disabled
                aria-label="{n.name} (bypassed)"
              />
            </span>
          {:else}
            <span class="value flag">bypassed</span>
            <span></span>
          {/if}
          <span class="row-actions">
            <button
              type="button"
              class="bypass-btn"
              disabled={!editable}
              aria-pressed="true"
              title="Re-enable {label(b.effect)}"
              aria-label="Re-enable {label(b.effect)}"
              onclick={() => restoreEffect(b.id)}
            >⏻</button>
            <button type="button" class="remove" disabled={!editable} onclick={() => removeBypassed(b.id)} aria-label="Remove bypassed {label(b.effect)}">remove</button>
          </span>
        </li>
      {/each}
    </ul>
  {:else}
    <p class="empty">This clip plays as it is.</p>
  {/if}

  {#if editable && !empty}
    <div class="adder">
      {#if addable.numbers.length}
        <div class="group">
          <span class="glabel">with a value</span>
          <div class="chips">
            {#each addable.numbers as k (k)}
              <button type="button" class="chip" onclick={() => add(blank(k))}>+ {NUMERIC[k].name}</button>
            {/each}
          </div>
        </div>
      {/if}
      {#if addable.flags.length}
        <div class="group">
          <span class="glabel">no parameter</span>
          <div class="chips">
            {#each addable.flags as f (f.type)}
              <button type="button" class="chip" onclick={() => add({ type: f.type } as Effect)}>+ {f.label}</button>
            {/each}
          </div>
        </div>
      {/if}
      {#if addable.glitches.length}
        <div class="group">
          <span class="glabel">glitch</span>
          <div class="chips">
            {#each addable.glitches as g (g)}
              <button type="button" class="chip glitch" onclick={() => add({ type: 'glitch', name: g })}>+ {g}</button>
            {/each}
          </div>
        </div>
      {/if}
    </div>
  {/if}

  {#if hasPicture(clip)}
    <div class="place">
      <div class="group">
        <span class="glabel">picture in picture</span>
        <div class="chips">
          {#each PRESETS as p (p.key)}
            <button type="button" class="chip" class:active={placed === p.key}
                    aria-pressed={placed === p.key}
                    disabled={!editable || !onplace}
                    onclick={() => usePlace(p)}>{p.label}</button>
          {/each}
        </div>
      </div>
      <p class="hint">the box only shows where this clip overlaps a clip on another track; no box = the default box, bottom-right half</p>
    </div>
  {/if}
</section>

<style>
  .effects { padding: .8rem 1rem 1rem; display: flex; flex-direction: column; gap: .6rem; }
  .head { display: flex; align-items: center; gap: .6rem; flex-wrap: wrap; }
  .head .section-label { margin: 0; }
  .head .clip { font-size: .8rem; font-weight: 500; color: var(--text); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 40ch; }
  .head .count { color: var(--dim); font-size: .7rem; }
  .fx-clip-btns { margin-left: auto; display: inline-flex; gap: .3rem; }
  .fx-btn { font-size: .68rem; padding: .18rem .5rem; border-radius: 4px; }
  .warn { margin: 0; color: var(--amber); font-size: .75rem; }

  .presets-bar { display: grid; grid-template-columns: 6.5rem minmax(0, 1fr); align-items: center; gap: .6rem; padding-top: .2rem; }
  .chip.preset { border-color: var(--line-2); color: var(--yellow); }
  .chip.preset:hover:not(:disabled) { border-color: var(--yellow); background: color-mix(in srgb, var(--yellow) 12%, transparent); }

  .rows { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; }
  .row { display: grid; grid-template-columns: minmax(6.5rem, 10rem) minmax(5.5rem, auto) minmax(8rem, 1fr) auto; align-items: center; gap: .5rem .7rem; padding: .35rem 0; border-top: 1px solid var(--line); }
  .row:first-child { border-top: 0; }
  .row.bypassed { opacity: .48; }
  .row.bypassed .name, .row.bypassed .value { text-decoration: line-through; }
  .name { color: var(--muted); font-size: .74rem; }
  .value { color: var(--text); font-size: .76rem; font-variant-numeric: tabular-nums; white-space: nowrap; }
  .value em { color: var(--dim); font-style: normal; font-size: .7rem; }
  .value.flag { color: var(--dim); }
  .slider-cell { display: inline-flex; align-items: center; gap: .35rem; min-width: 0; }
  .slider-cell input[type='range'] { flex: 1; min-width: 5.5rem; accent-color: var(--yellow); cursor: pointer; }
  .reset-btn { font-size: .7rem; padding: .12rem .35rem; min-width: 22px; color: var(--muted); }
  .row-actions { display: inline-flex; align-items: center; gap: .25rem; justify-self: end; }
  .row-actions button { font-size: .7rem; padding: .18rem .45rem; }
  .bypass-btn { color: var(--dim); }
  .bypass-btn.active { color: var(--green); border-color: var(--green); }
  .empty { margin: 0; color: var(--dim); font-size: .76rem; }

  .inline-edit { display: flex; align-items: center; gap: .35rem; flex-wrap: wrap; }
  .inline-edit input { flex: 1; min-width: 10rem; max-width: 24rem; padding: .22rem .45rem; font-size: .76rem; }
  .inline-edit button, .span-edit button, .note-edit button:not(.chip) { font-size: .7rem; padding: .2rem .5rem; }
  .cap-col { display: flex; flex-direction: column; gap: .25rem; }
  .src-info { font-size: .74rem; color: var(--muted); }
  .span-edit { display: flex; align-items: center; gap: .5rem; flex-wrap: wrap; font-size: .72rem; color: var(--dim); }
  .span-edit label { display: inline-flex; align-items: center; gap: .3rem; }
  .span-edit input { width: 5.8rem; padding: .2rem .4rem; font-size: .74rem; text-align: right; }
  .note-edit { display: flex; align-items: center; gap: .45rem; flex-wrap: wrap; }
  .note-pill { font-size: .74rem; color: var(--yellow); font-variant-numeric: tabular-nums; padding: .14rem .5rem; border: 1px solid var(--line); border-radius: 999px; background: var(--surface); }
  .note-field { display: inline-flex; align-items: center; gap: .3rem; font-size: .72rem; color: var(--dim); }
  .note-field input { width: 4.8rem; padding: .2rem .4rem; font-size: .74rem; text-align: right; }
  .note-vel { display: inline-flex; align-items: center; gap: .35rem; font-size: .72rem; color: var(--dim); font-variant-numeric: tabular-nums; }
  .note-vel input { width: 7rem; }

  .adder { display: flex; flex-direction: column; gap: .45rem; border-top: 1px dashed var(--line); padding-top: .65rem; }
  .group { display: grid; grid-template-columns: 6.5rem minmax(0, 1fr); align-items: baseline; gap: .6rem; }
  .glabel { color: var(--dim); font-size: .66rem; letter-spacing: .5px; text-transform: uppercase; }
  .chips { display: flex; flex-wrap: wrap; gap: .3rem; }
  .chip { font-size: .7rem; padding: .18rem .5rem; border-radius: 999px; color: var(--muted); }
  .chip:hover:not(:disabled) { color: var(--text); }
  .chip.glitch { border-style: dashed; }
  .chip.active { color: var(--text); border-color: var(--muted); background: var(--line); }

  .place { display: flex; flex-direction: column; gap: .4rem; border-top: 1px dashed var(--line); padding-top: .65rem; }
  .hint { margin: 0; color: var(--dim); font-size: .7rem; }

  @media (max-width: 650px) {
    .row { grid-template-columns: minmax(0, 1fr) auto; }
    .slider-cell { grid-column: 1 / -1; }
    .group, .presets-bar { grid-template-columns: minmax(0, 1fr); }
  }
</style>
