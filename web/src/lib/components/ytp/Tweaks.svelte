<script lang="ts">
  import { onMount } from 'svelte';
  import { api, errorText } from '#lib/api.ts';
  import { can } from '#lib/auth.ts';
  import { storage } from '#lib/store.ts';
  import type { MidiEntry } from '#lib/types.ts';
  import {
    DEFAULTS,
    PRESETS,
    SLIDERS,
    TOGGLES,
    isTuned,
    matchesPreset,
    withDefaults,
    type Options
  } from '#lib/ytp/options.ts';

  interface SingMidiMeta {
    id: string;
    name: string;
    parts: { id: string; name: string; role: string }[];
  }

  let {
    opts = $bindable(),
    open,
    corpusName = ''
  }: {
    opts: Options;
    open: boolean;
    corpusName?: string;
  } = $props();

  const mainSliders = SLIDERS.filter((o) => !o.sing);
  const singSliders = SLIDERS.filter((o) => o.sing);
  const tuned = $derived(isTuned(opts));

  const num = (k: string) => Number(opts[k]);
  const pct = (min: number, max: number, v: number) => `${((v - min) / (max - min)) * 100}%`;

  // ── MIDI tune picker ──────────────────────────────────────────────────────
  let singParts = $state<SingMidiMeta | null>(storage.get<SingMidiMeta | null>('ytp-sing-parts', null));
  let midiLibrary = $state<MidiEntry[]>([]);
  let midiStatus = $state('');

  $effect(() => {
    storage.set('ytp-sing-parts', singParts);
  });

  async function loadLibrary() {
    if (!$can('generate.ytpmv')) return;
    try {
      midiLibrary = await api.ytpmv.library();
    } catch {
      /* optional */
    }
  }

  async function uploadMidi(e: Event & { currentTarget: HTMLInputElement }) {
    const f = e.currentTarget.files?.[0];
    if (!f) return;
    e.currentTarget.value = '';
    midiStatus = 'reading it…';
    try {
      const res = await api.ytpmv.upload(f, corpusName || undefined);
      const parts = (res.parts || []).filter((p) => !p.is_drums && !String(p.role).startsWith('drums'));
      singParts = { id: res.midi_id, name: f.name, parts: parts.map((p) => ({ id: p.id, name: p.name, role: p.role })) };
      opts = { ...opts, sing_midi: res.midi_id, sing_part: '' };
      midiStatus = f.name;
      await loadLibrary();
    } catch (err) {
      midiStatus = errorText(err);
    }
  }

  async function selectLibraryMidi(mid: string) {
    if (!mid) {
      opts = { ...opts, sing_midi: '', sing_part: '' };
      midiStatus = '';
      return;
    }
    midiStatus = 'loading MIDI…';
    try {
      const res = await api.ytpmv.open(mid, corpusName || undefined);
      const parts = (res.parts || []).filter((p) => !p.is_drums && !String(p.role).startsWith('drums'));
      singParts = {
        id: res.midi_id,
        name: res.title || mid,
        parts: parts.map((p) => ({ id: p.id, name: p.name, role: p.role }))
      };
      opts = { ...opts, sing_midi: mid, sing_part: '' };
      midiStatus = singParts.name;
    } catch (err) {
      midiStatus = errorText(err);
    }
  }

  function clearMidi() {
    opts = { ...opts, sing_midi: '', sing_part: '' };
    midiStatus = '';
  }

  // ── Per-corpus splice_mode & max_units ────────────────────────────────────
  let spliceMode = $state<'strict' | 'loose' | 'desperate'>('strict');
  let maxUnits = $state<number>(8);
  let minUnits = $state(2);
  let maxUnitsCap = $state(24);
  let defUnits = $state(8);
  let settingsBusy = $state(false);
  let settingsLoaded = $state(false);
  let settingsStatus = $state('');

  async function loadCorpusSettings(name: string) {
    if (!name) {
      settingsLoaded = false;
      return;
    }
    try {
      const s = await api.corpora.settings(name);
      if (name !== corpusName) return;
      const m = s.splice_mode ?? s.mode;
      if (m === 'strict' || m === 'loose' || m === 'desperate') spliceMode = m;
      const u = s.max_units ?? s.units;
      if (typeof u === 'number' && Number.isFinite(u)) maxUnits = u;
      if (typeof s.min === 'number') minUnits = s.min;
      if (typeof s.max === 'number') maxUnitsCap = s.max;
      if (typeof s.default === 'number') defUnits = s.default;
      settingsLoaded = true;
      settingsStatus = '';
    } catch {
      settingsLoaded = false;
    }
  }

  $effect(() => {
    const name = corpusName;
    void loadCorpusSettings(name);
  });

  async function changeSpliceMode(next: 'strict' | 'loose' | 'desperate') {
    spliceMode = next;
    settingsStatus = '';
    if (corpusName && $can('corpus.edit')) {
      settingsBusy = true;
      try {
        await api.corpora.saveSettings(corpusName, { splice_mode: next });
        opts = { ...opts, splice_mode: '' };
      } catch (err) {
        settingsStatus = errorText(err);
        opts = { ...opts, splice_mode: next };
      } finally {
        settingsBusy = false;
      }
    } else {
      opts = { ...opts, splice_mode: next };
    }
  }

  async function changeMaxUnits(raw: string) {
    const parsed = parseInt(raw, 10);
    if (!Number.isFinite(parsed)) {
      void loadCorpusSettings(corpusName);
      return;
    }
    const clamped = Math.max(minUnits, Math.min(maxUnitsCap, parsed));
    maxUnits = clamped;
    settingsStatus = '';
    if (corpusName && $can('corpus.edit')) {
      settingsBusy = true;
      try {
        await api.corpora.saveSettings(corpusName, { max_units: clamped });
        opts = { ...opts, max_units: 0 };
      } catch (err) {
        settingsStatus = errorText(err);
        opts = { ...opts, max_units: clamped };
      } finally {
        settingsBusy = false;
      }
    } else {
      opts = { ...opts, max_units: clamped };
    }
  }

  onMount(() => {
    void loadLibrary();
  });
</script>

{#snippet slider(o: (typeof SLIDERS)[number])}
  <label class="slider" title={o.hint}>
    <span class="name">{o.name}</span><output>{o.fmt(num(o.key))}</output>
    <input
      type="range"
      min={o.min}
      max={o.max}
      step={o.step}
      value={num(o.key)}
      style:--p={pct(o.min, o.max, num(o.key))}
      oninput={(e) => (opts = { ...opts, [o.key]: Number(e.currentTarget.value) })}
    />
  </label>
{/snippet}

<div class="tweaks" class:open id="tweaks">
  <div class="inner">
    <div class="body">
      <div class="presets" role="group" aria-label="Presets">
        {#each PRESETS as p (p.name)}
          <button type="button" class:on={matchesPreset(opts, p)} onclick={() => (opts = withDefaults({ ...p.opts, splice_mode: opts.splice_mode ?? '', max_units: opts.max_units ?? 0 }))}>{p.name}</button>
        {/each}
      </div>

      <div class="sliders">
        {#each mainSliders as o (o.key)}{@render slider(o)}{/each}
      </div>

      <div class="toggles">
        {#each TOGGLES as o (o.key)}
          <label class="switch" title={o.hint}>
            <input
              type="checkbox"
              checked={!!opts[o.key]}
              onchange={(e) => (opts = { ...opts, [o.key]: e.currentTarget.checked })}
            />
            <span class="track"></span>
            {o.name}
          </label>
        {/each}
      </div>

      {#if tuned}
        <div class="sing-panel">
          <div class="section-label" style="margin:0">the tune</div>
          <div class="sliders">
            {#each singSliders as o (o.key)}{@render slider(o)}{/each}
          </div>
          <div class="sing-midi">
            <label title="Sing to the top line of a MIDI file instead of a tune shape, one note a word">
              tune from a MIDI
              <input type="file" accept=".mid,.midi,audio/midi" onchange={uploadMidi} />
            </label>
            {#if midiLibrary.length > 0}
              <select
                title="Or pick an uploaded MIDI from your library"
                value={String(opts.sing_midi || '')}
                onchange={(e) => void selectLibraryMidi(e.currentTarget.value)}
              >
                <option value="">or library MIDI…</option>
                {#each midiLibrary as m (m.midi_id)}
                  <option value={m.midi_id}>{m.title || m.midi_id}</option>
                {/each}
              </select>
            {/if}
            {#if opts.sing_midi && singParts && singParts.parts.length > 0}
              <select
                title="Which part of the file is the tune"
                value={String(opts.sing_part || '')}
                onchange={(e) => (opts = { ...opts, sing_part: e.currentTarget.value })}
              >
                <option value="">the lead</option>
                {#each singParts.parts as p (p.id)}
                  <option value={p.id}>{p.name} ({p.role})</option>
                {/each}
              </select>
            {/if}
            {#if opts.sing_midi || midiStatus}
              <span class="hint">{midiStatus || singParts?.name || 'a MIDI file'}</span>
            {/if}
            {#if opts.sing_midi}
              <button type="button" class="linkish" onclick={clearMidi}>use the tune shape</button>
            {/if}
          </div>
          <div class="hint"><b>Click a word chip</b> to move that word up or down from the tune.</div>
        </div>
      {/if}

      <div class="voice-settings">
        <span>{settingsLoaded && $can('corpus.edit') ? 'for this voice' : 'for this sentence'}</span>
        <label title="How hard to try for a word the voice never said">
          effort
          <select
            disabled={settingsBusy}
            value={opts.splice_mode ? String(opts.splice_mode) : spliceMode}
            onchange={(e) => void changeSpliceMode(e.currentTarget.value as 'strict' | 'loose' | 'desperate')}
          >
            <option value="strict">strict — real clips only</option>
            <option value="loose">loose — near-enough sounds</option>
            <option value="desperate">desperate — say it regardless</option>
          </select>
        </label>
        <label title="{minUnits}-{maxUnitsCap}, normally {defUnits}. How many pieces a word may be built from. Every piece is a join, and a join is where a splice sounds like one.">
          pieces
          <input
            class="units-input"
            type="number"
            min={minUnits}
            max={maxUnitsCap}
            step="1"
            disabled={settingsBusy}
            value={Number(opts.max_units) >= 2 ? Number(opts.max_units) : maxUnits}
            onchange={(e) => void changeMaxUnits(e.currentTarget.value)}
          />
        </label>
        {#if settingsStatus}<span class="err">{settingsStatus}</span>{/if}
        <button type="button" class="linkish" onclick={() => (opts = { ...DEFAULTS })}>reset tweaks</button>
      </div>
    </div>
  </div>
</div>

<style>
  .tweaks { display: grid; grid-template-rows: 0fr; transition: grid-template-rows .28s var(--ease); }
  .tweaks.open { grid-template-rows: 1fr; }
  .tweaks > .inner { overflow: hidden; min-height: 0; }
  .tweaks .body { padding: 1rem .35rem .25rem; display: flex; flex-direction: column; gap: 1rem; }
  .presets { display: flex; flex-wrap: wrap; gap: .35rem; }
  .presets button {
    cursor: pointer; background: var(--raised); border: 1px solid var(--line-2); border-radius: 999px;
    padding: .32rem .75rem; font-size: .75rem; color: var(--muted); transition: all .15s;
  }
  .presets button:hover { color: var(--text); border-color: #4a4a52; background: var(--raised); }
  .presets button.on { color: #000; background: var(--yellow); border-color: var(--yellow); }
  .sliders { display: grid; grid-template-columns: repeat(auto-fit, minmax(210px, 1fr)); gap: .9rem 1.4rem; }
  .slider { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: .35rem .5rem; align-items: center; }
  .slider .name { color: var(--muted); font-size: .75rem; white-space: nowrap; }
  .slider output { color: var(--text); font-size: .75rem; font-variant-numeric: tabular-nums; text-align: right; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .slider input { grid-column: 1 / -1; }
  .toggles { display: flex; flex-wrap: wrap; gap: .6rem 1.4rem; }
  .sing-panel { border-top: 1px dashed var(--line); padding-top: .9rem; display: flex; flex-direction: column; gap: .9rem; }
  .sing-midi { display: flex; flex-wrap: wrap; align-items: center; gap: .5rem .8rem; color: var(--muted); font-size: .75rem; }
  .sing-midi label { display: inline-flex; align-items: center; gap: .5rem; }
  .voice-settings {
    display: flex; flex-wrap: wrap; align-items: center; gap: .5rem .9rem;
    border-top: 1px dashed var(--line); padding-top: .9rem; color: var(--dim); font-size: .72rem;
  }
  .voice-settings label { display: inline-flex; align-items: center; gap: .45rem; color: var(--muted); font-size: .75rem; }
  .units-input {
    width: 3.6rem; background: var(--raised); border: 1px solid var(--line-2); border-radius: 8px;
    padding: .35rem .4rem; text-align: center; font-size: .8rem;
  }
  .voice-settings .linkish { margin-left: auto; }
</style>
