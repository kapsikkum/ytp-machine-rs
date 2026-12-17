<script lang="ts">
  import { goto } from '$app/navigation';
  import { onDestroy, onMount } from 'svelte';
  import { api, errorText } from '#lib/api.ts';
  import { can } from '#lib/auth.ts';
  import type { Project } from '#lib/project.ts';
  import type { MediaAsset, MidiEntry } from '#lib/types.ts';
  import { corpora, selectedVoice } from '#lib/voice.ts';
  import { PRESETS, matchesPreset, serializeYtpOptions, withDefaults, type Options } from '#lib/ytp/options.ts';

  let {
    project,
    canWrite,
    playhead,
    mode = 'both',
    onInsertPlan,
    onAddGenerated,
    onInsertMedia
  }: {
    project: Project;
    canWrite: boolean;
    playhead: number;
    mode?: 'both' | 'say' | 'ytpmv';
    onInsertPlan: (planned: Project, mode: 'playhead' | 'append', label: string) => void;
    onAddGenerated: (prompt: string, voice: string, mode: 'playhead' | 'append') => void;
    onInsertMedia: (asset: MediaAsset, mode: 'playhead' | 'append') => void;
  } = $props();

  const MINI_PRESET_NAMES = new Set([
    'natural',
    'choppy',
    'rapid fire',
    'chipmunk',
    'slow and low',
    'sing',
    'miku'
  ]);
  const MINI_PRESETS = PRESETS.filter((p) => MINI_PRESET_NAMES.has(p.name));

  const CHIP_OPTIONS: { value: string; label: string }[] = [
    { value: '', label: 'none' },
    { value: 'md', label: 'md' },
    { value: 'md-voice', label: 'md-voice' },
    { value: 'nes', label: 'nes' },
    { value: 'nes-voice', label: 'nes-voice' },
    { value: 'gb', label: 'gb' },
    { value: 'snes', label: 'snes' },
    { value: 'opl3', label: 'opl3' },
    { value: 'sid', label: 'sid' }
  ];

  const LENGTH_OPTIONS: { value: string; label: string }[] = [
    { value: '15', label: '15s' },
    { value: '30', label: '30s' },
    { value: '60', label: '60s' },
    { value: '0', label: 'whole' }
  ];

  let insertMode = $state<'playhead' | 'append'>('playhead');

  // ── Mini Say ────────────────────────────────────────────────────────────────
  let sayVoiceOverride = $state<string | null>(null);
  let sayText = $state('');
  let sayOpts = $state<Options>(withDefaults({}));
  let sayBusy = $state(false);
  let sayError = $state('');

  const defaultVoice = $derived(project.corpus || $selectedVoice || $corpora[0]?.name || '');
  const sayVoice = $derived(
    sayVoiceOverride && $corpora.some((c) => c.name === sayVoiceOverride) ? sayVoiceOverride : defaultVoice
  );
  const canSay = $derived(canWrite && $can('generate.ytp'));

  async function addSayClips() {
    const text = sayText.trim();
    if (!canSay || sayBusy || !text) return;
    sayBusy = true;
    sayError = '';
    try {
      const r = await api.ytp.plan({
        text,
        voice: sayVoice || undefined,
        captions: project.captions,
        options: serializeYtpOptions(sayOpts)
      });
      if (!r.project) throw new Error('the server returned no planned project');
      onInsertPlan(r.project, insertMode, 'say');
    } catch (e) {
      sayError = errorText(e);
    } finally {
      sayBusy = false;
    }
  }

  function addSayGenerated() {
    const text = sayText.trim();
    if (!canWrite || sayBusy || !text) return;
    sayError = '';
    onAddGenerated(text, sayVoice, insertMode);
  }

  function onSayKeydown(e: KeyboardEvent) {
    if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      void addSayClips();
    }
  }

  function updateSpeed(raw: string, clamp: boolean) {
    const n = Number(raw);
    if (!Number.isFinite(n)) return;
    const v = clamp ? Math.min(2, Math.max(0.5, n)) : n;
    sayOpts = { ...sayOpts, speed: v };
  }

  function updatePitch(raw: string, clamp: boolean) {
    const n = Number(raw);
    if (!Number.isFinite(n)) return;
    const v = clamp ? Math.min(12, Math.max(-12, Math.round(n))) : Math.round(n);
    sayOpts = { ...sayOpts, pitch: v };
  }

  // ── Mini YTPMV ──────────────────────────────────────────────────────────────
  let midiEntries = $state<MidiEntry[]>([]);
  let midiLoading = $state(false);
  let selectedMidiId = $state('');
  let uploadingMidi = $state(false);

  let ytpmvVoiceOverride = $state<string | null>(null);
  let ytpmvChip = $state('');
  let ytpmvLen = $state('30');
  let ytpmvSpeed = $state(1);
  let ytpmvTranspose = $state(0);
  let ytpmvSynth = $state(false);
  let ytpmvAction = $state<'timeline' | 'project' | null>(null);
  let ytpmvStatus = $state('');
  let ytpmvError = $state('');
  const ytpmvBusy = $derived(ytpmvAction !== null);
  let destroyed = false;

  const ytpmvVoice = $derived(
    ytpmvVoiceOverride && $corpora.some((c) => c.name === ytpmvVoiceOverride) ? ytpmvVoiceOverride : defaultVoice
  );
  const canYtpmv = $derived(canWrite && $can('generate.ytpmv'));

  async function loadMidis() {
    if (!$can('generate.ytpmv')) return;
    midiLoading = true;
    try {
      const list = await api.ytpmv.library();
      midiEntries = list;
      if (!selectedMidiId || !list.some((m) => m.midi_id === selectedMidiId)) {
        selectedMidiId = list[0]?.midi_id ?? '';
      }
    } catch (e) {
      ytpmvError = errorText(e);
    } finally {
      midiLoading = false;
    }
  }

  onMount(() => {
    if (mode !== 'say') void loadMidis();
  });

  onDestroy(() => {
    destroyed = true;
  });

  async function onMidiUpload(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    input.value = '';
    if (!file || uploadingMidi || !canYtpmv) return;
    uploadingMidi = true;
    ytpmvError = '';
    try {
      const res = await api.ytpmv.upload(file, ytpmvVoice || undefined);
      await loadMidis();
      selectedMidiId = res.midi_id;
    } catch (err) {
      ytpmvError = errorText(err);
    } finally {
      uploadingMidi = false;
    }
  }

  function toggleSynth(checked: boolean) {
    ytpmvSynth = checked;
    if (checked && ytpmvChip.endsWith('-voice')) {
      ytpmvChip = ytpmvChip.replace(/-voice$/, '');
    }
  }

  function buildYtpmvParams() {
    const maxSeconds = Number(ytpmvLen);
    const speed = Number.isFinite(ytpmvSpeed) && ytpmvSpeed > 0 ? Math.min(4, Math.max(0.25, ytpmvSpeed)) : 1;
    const transpose = Number.isFinite(ytpmvTranspose) ? Math.min(24, Math.max(-24, Math.round(ytpmvTranspose))) : 0;
    const options: Record<string, unknown> = {
      ...(maxSeconds > 0 ? { max_seconds: maxSeconds } : {}),
      speed,
      transpose,
      synth: ytpmvSynth,
      ...(ytpmvChip ? { chip: ytpmvChip } : {}),
      layout: 'classic'
    };
    const voice = ytpmvSynth ? undefined : ytpmvVoice || undefined;
    const title = midiEntries.find((m) => m.midi_id === selectedMidiId)?.title?.trim() || selectedMidiId || 'song';
    return { midi_id: selectedMidiId, voice, options, title };
  }

  async function addSongToTimeline() {
    if (!canYtpmv || ytpmvBusy || !selectedMidiId) return;
    ytpmvAction = 'timeline';
    ytpmvError = '';
    ytpmvStatus = 'starting render…';
    try {
      const { midi_id, voice, options, title } = buildYtpmvParams();
      const { job_id: jobId } = await api.ytpmv.render({
        midi_id,
        voice,
        options,
        parts: []
      });

      ytpmvStatus = 'rendering 0%…';
      let job = await api.jobs.get(jobId);
      while (job.state === 'queued' || job.state === 'running') {
        const pct = Math.max(0, Math.min(100, Math.round((job.progress ?? 0) * 100)));
        ytpmvStatus = `rendering ${pct}%…`;
        await new Promise<void>((resolve) => setTimeout(resolve, 600));
        if (destroyed) return;
        job = await api.jobs.get(jobId);
      }

      if (job.state !== 'done') {
        throw new Error(job.error || `render ${job.state}`);
      }

      ytpmvStatus = 'saving to media…';
      const safeTitle = title.replace(/[\\/:*?"<>|]+/g, '_').trim() || 'song';
      const asset = await api.media.fromJob(jobId, safeTitle);
      if (destroyed) return;
      onInsertMedia(asset, insertMode);
    } catch (e) {
      if (!destroyed) ytpmvError = errorText(e);
    } finally {
      if (!destroyed) {
        ytpmvAction = null;
        ytpmvStatus = '';
      }
    }
  }

  async function openAsSongProject() {
    if (!canYtpmv || ytpmvBusy || !selectedMidiId) return;
    ytpmvAction = 'project';
    ytpmvError = '';
    try {
      const { midi_id, voice, options, title } = buildYtpmvParams();
      const r = await api.ytpmv.plan({
        midi_id,
        options,
        voice
      });
      if (!r.project) throw new Error('the server returned no planned project');
      const created = await api.projects.create(r.project, title);
      if (destroyed) return;
      await goto(`/studio?project=${created.id}`);
    } catch (e) {
      if (!destroyed) ytpmvError = errorText(e);
    } finally {
      if (!destroyed) ytpmvAction = null;
    }
  }
</script>

<aside class="studio-dock" aria-label="Quick generators">
  <div class="card dock-mode">
    <span class="section-label">insert at</span>
    <div class="seg" role="group" aria-label="Insert position">
      <button
        type="button"
        class:on={insertMode === 'playhead'}
        aria-pressed={insertMode === 'playhead'}
        onclick={() => (insertMode = 'playhead')}
      >
        at playhead ({Math.max(0, playhead).toFixed(1)}s)
      </button>
      <button
        type="button"
        class:on={insertMode === 'append'}
        aria-pressed={insertMode === 'append'}
        onclick={() => (insertMode = 'append')}
      >
        at end
      </button>
    </div>
  </div>

  {#if mode === 'both' || mode === 'say'}
  <section class="card dock-card">
    <div class="dock-head">
      <span class="section-label">mini say</span>
      <a class="dock-link" href="/">full say ↗</a>
    </div>

    <label class="field">
      <span class="lbl">voice</span>
      <select
        value={sayVoice}
        disabled={!canSay || sayBusy || $corpora.length === 0}
        onchange={(e) => (sayVoiceOverride = e.currentTarget.value)}
      >
        {#if $corpora.length === 0}
          <option value="">no voice installed</option>
        {:else}
          {#each $corpora as c (c.name)}
            <option value={c.name}>{c.name}</option>
          {/each}
        {/if}
      </select>
    </label>

    <textarea
      rows="3"
      bind:value={sayText}
      maxlength="4000"
      spellcheck="false"
      disabled={!canWrite || sayBusy}
      placeholder={'what should it say? e.g. hello ~world~ *sfx* word{shake}…'}
      aria-label="Mini Say prompt"
      onkeydown={onSayKeydown}
    ></textarea>

    <div class="presets" role="group" aria-label="Say presets">
      {#each MINI_PRESETS as preset (preset.name)}
        {@const active = matchesPreset(sayOpts, preset)}
        <button
          type="button"
          class="pill"
          class:on={active}
          aria-pressed={active}
          disabled={!canSay || sayBusy}
          onclick={() => (sayOpts = withDefaults(preset.opts))}
        >
          {preset.name}
        </button>
      {/each}
    </div>

    <div class="controls-grid">
      <label class="mini-num">
        <span>speed</span>
        <input
          type="number"
          min="0.5"
          max="2"
          step="0.05"
          value={sayOpts.speed}
          disabled={!canSay || sayBusy}
          oninput={(e) => updateSpeed(e.currentTarget.value, false)}
          onchange={(e) => updateSpeed(e.currentTarget.value, true)}
        />
      </label>
      <label class="mini-num">
        <span>pitch</span>
        <input
          type="number"
          min="-12"
          max="12"
          step="1"
          value={sayOpts.pitch}
          disabled={!canSay || sayBusy}
          oninput={(e) => updatePitch(e.currentTarget.value, false)}
          onchange={(e) => updatePitch(e.currentTarget.value, true)}
        />
      </label>
      <label class="switch">
        <input
          type="checkbox"
          checked={Boolean(sayOpts.sing)}
          disabled={!canSay || sayBusy}
          onchange={(e) => (sayOpts = { ...sayOpts, sing: e.currentTarget.checked })}
        />
        <span class="track"></span>
        <span>sing</span>
      </label>
      <label class="switch">
        <input
          type="checkbox"
          checked={Boolean(sayOpts.vocode)}
          disabled={!canSay || sayBusy}
          onchange={(e) => (sayOpts = { ...sayOpts, vocode: e.currentTarget.checked })}
        />
        <span class="track"></span>
        <span>vocode</span>
      </label>
    </div>

    {#if sayError}
      <p class="err" role="alert">{sayError}</p>
    {/if}

    <div class="actions">
      <button
        type="button"
        class="primary"
        disabled={!canSay || sayBusy || !sayText.trim() || !sayVoice}
        title="Plan sentence clips and add to timeline (Ctrl+Enter)"
        onclick={() => void addSayClips()}
      >
        {sayBusy ? 'planning…' : '+ add clips to timeline'}
      </button>
      <button
        type="button"
        class="secondary"
        disabled={!canWrite || sayBusy || !sayText.trim()}
        title="Add a single generated clip (expands on render)"
        onclick={addSayGenerated}
      >
        + generated clip
      </button>
    </div>
  </section>
  {/if}

  {#if mode === 'both' || mode === 'ytpmv'}
  <section class="card dock-card">
    <div class="dock-head">
      <span class="section-label">mini ytpmv</span>
      <a class="dock-link" href="/ytpmv">full ytpmv ↗</a>
    </div>

    <div class="midi-row">
      <select
        bind:value={selectedMidiId}
        disabled={!canYtpmv || midiLoading || uploadingMidi || ytpmvBusy || midiEntries.length === 0}
        aria-label="Select MIDI from library"
      >
        {#if midiLoading}
          <option value="">loading midis…</option>
        {:else if midiEntries.length === 0}
          <option value="">no midis in library — upload a .mid</option>
        {:else}
          {#each midiEntries as m (m.midi_id)}
            <option value={m.midi_id}>{m.title || m.midi_id} ({Math.round(m.duration)}s)</option>
          {/each}
        {/if}
      </select>
      <label class="upload-btn" class:disabled={!canYtpmv || uploadingMidi || ytpmvBusy}>
        <input
          type="file"
          accept=".mid,.midi,.kar,.smf"
          disabled={!canYtpmv || uploadingMidi || ytpmvBusy}
          onchange={onMidiUpload}
        />
        <span>{uploadingMidi ? 'uploading…' : 'upload'}</span>
      </label>
    </div>

    <div class="ytpmv-grid">
      <label class="field">
        <span class="lbl">voice</span>
        <select
          value={ytpmvVoice}
          disabled={!canYtpmv || ytpmvBusy || ytpmvSynth || $corpora.length === 0}
          onchange={(e) => (ytpmvVoiceOverride = e.currentTarget.value)}
        >
          {#if $corpora.length === 0}
            <option value="">none</option>
          {:else}
            {#each $corpora as c (c.name)}
              <option value={c.name}>{c.name}</option>
            {/each}
          {/if}
        </select>
      </label>

      <label class="field">
        <span class="lbl">chip</span>
        <select bind:value={ytpmvChip} disabled={!canYtpmv || ytpmvBusy}>
          {#each CHIP_OPTIONS as c (c.value)}
            <option value={c.value}>{c.label}</option>
          {/each}
        </select>
      </label>

      <label class="field">
        <span class="lbl">length</span>
        <select bind:value={ytpmvLen} disabled={!canYtpmv || ytpmvBusy}>
          {#each LENGTH_OPTIONS as l (l.value)}
            <option value={l.value}>{l.label}</option>
          {/each}
        </select>
      </label>

      <label class="mini-num">
        <span>speed</span>
        <input
          type="number"
          min="0.25"
          max="4"
          step="0.05"
          bind:value={ytpmvSpeed}
          disabled={!canYtpmv || ytpmvBusy}
        />
      </label>

      <label class="mini-num">
        <span>transpose</span>
        <input
          type="number"
          min="-24"
          max="24"
          step="1"
          bind:value={ytpmvTranspose}
          disabled={!canYtpmv || ytpmvBusy}
        />
      </label>

      <label class="switch chip-only">
        <input
          type="checkbox"
          checked={ytpmvSynth}
          disabled={!canYtpmv || ytpmvBusy}
          onchange={(e) => toggleSynth(e.currentTarget.checked)}
        />
        <span class="track"></span>
        <span>chip only</span>
      </label>
    </div>

    {#if ytpmvError}
      <p class="err" role="alert">{ytpmvError}</p>
    {/if}

    <div class="actions">
      <button
        type="button"
        class="primary"
        disabled={!canYtpmv || ytpmvBusy || !selectedMidiId || (!ytpmvSynth && !ytpmvVoice)}
        title="Render this MIDI song to MP4 and insert it on the timeline"
        onclick={() => void addSongToTimeline()}
      >
        {ytpmvAction === 'timeline' ? ytpmvStatus || 'rendering…' : '+ add song to timeline'}
      </button>
      <button
        type="button"
        class="secondary"
        disabled={!canYtpmv || ytpmvBusy || !selectedMidiId || (!ytpmvSynth && !ytpmvVoice)}
        title="Create and open a generator-backed song project for per-note editing"
        onclick={() => void openAsSongProject()}
      >
        {ytpmvAction === 'project' ? 'opening…' : 'open as song project'}
      </button>
    </div>
  </section>
  {/if}
</aside>

<style>
  .studio-dock {
    display: flex;
    flex-direction: column;
    gap: .75rem;
    min-width: 0;
  }

  .dock-mode {
    padding: .55rem .8rem;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: .5rem;
    flex-wrap: wrap;
  }
  .dock-mode .section-label { margin: 0; }
  .seg {
    display: inline-flex;
    gap: 2px;
    padding: 2px;
    background: var(--bg);
    border: 1px solid var(--line);
    border-radius: 8px;
  }
  .seg button {
    font-size: .7rem;
    padding: .2rem .5rem;
    border: 1px solid transparent;
    border-radius: 6px;
    background: transparent;
    color: var(--muted);
  }
  .seg button:hover:not(:disabled):not(.on) {
    color: var(--text);
    background: var(--surface);
    border-color: transparent;
  }
  .seg button.on {
    color: var(--yellow);
    background: rgba(255, 229, 0, .1);
    border-color: rgba(255, 229, 0, .4);
  }

  .dock-card {
    padding: .85rem .9rem;
    display: flex;
    flex-direction: column;
    gap: .6rem;
  }

  .dock-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: .5rem;
  }
  .dock-head .section-label { margin: 0; }
  .dock-link {
    font-size: .7rem;
    color: var(--blue);
    text-decoration: none;
    white-space: nowrap;
  }
  .dock-link:hover { text-decoration: underline; }

  .field {
    display: flex;
    flex-direction: column;
    gap: .22rem;
    min-width: 0;
  }
  .lbl {
    font-size: .68rem;
    color: var(--dim);
  }
  .field select,
  .midi-row select {
    width: 100%;
    min-width: 0;
    font-size: .74rem;
    padding: .3rem 1.5rem .3rem .5rem;
  }

  textarea {
    width: 100%;
    resize: vertical;
    min-height: 4.4rem;
    font-size: .78rem;
    line-height: 1.45;
    padding: .45rem .55rem;
    caret-color: var(--yellow);
  }

  .presets {
    display: flex;
    flex-wrap: wrap;
    gap: .28rem;
  }
  .pill {
    font-size: .66rem;
    padding: .16rem .48rem;
    border-radius: 999px;
    background: var(--surface);
    color: var(--muted);
  }
  .pill:hover:not(:disabled):not(.on) {
    color: var(--text);
  }
  button.on {
    color: var(--yellow);
    border-color: var(--yellow);
  }

  .controls-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: .45rem .6rem;
    align-items: center;
  }

  .mini-num {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: .35rem;
    font-size: .7rem;
    color: var(--muted);
    min-width: 0;
  }
  .mini-num input {
    width: 4.3rem;
    font-size: .74rem;
    padding: .22rem .38rem;
    text-align: right;
    font-variant-numeric: tabular-nums;
  }

  .midi-row {
    display: flex;
    align-items: center;
    gap: .4rem;
  }
  .midi-row select { flex: 1; }

  .upload-btn {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    background: var(--raised);
    border: 1px solid var(--line-2);
    border-radius: 8px;
    padding: .3rem .55rem;
    font-size: .72rem;
    color: var(--text);
    white-space: nowrap;
    flex: none;
    transition: border-color .15s, background .15s;
  }
  .upload-btn:hover:not(.disabled) { border-color: #4a4a52; background: #222226; }
  .upload-btn.disabled { opacity: .4; cursor: default; }
  .upload-btn input {
    position: absolute;
    inset: 0;
    opacity: 0;
    width: 100%;
    height: 100%;
    cursor: pointer;
  }
  .upload-btn.disabled input { cursor: default; }

  .ytpmv-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: .45rem .6rem;
    align-items: end;
  }
  .chip-only {
    font-size: .72rem;
    align-self: center;
  }

  .actions {
    display: flex;
    flex-direction: column;
    gap: .38rem;
    padding-top: .5rem;
    border-top: 1px solid var(--line);
  }
  .actions button {
    width: 100%;
    font-size: .74rem;
    padding: .4rem .65rem;
  }
  .actions button.secondary {
    background: transparent;
    border-color: var(--line);
    color: var(--muted);
    font-size: .71rem;
    padding: .3rem .6rem;
  }
  .actions button.secondary:hover:not(:disabled) {
    color: var(--text);
    border-color: var(--line-2);
    background: var(--raised);
  }

  .err {
    margin: 0;
    font-size: .72rem;
    color: var(--red);
    line-height: 1.35;
  }
</style>
