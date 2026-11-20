<script lang="ts">
  import { api, errorText } from '#lib/api.ts';
  import { can } from '#lib/auth.ts';
  import { corpora, loadCorpora, selectedVoice } from '#lib/voice.ts';
  import type { CorpusClip, CorpusDiagnostics, CorpusSource } from '#lib/types.ts';
  import TopBar from '#lib/components/TopBar.svelte';
  import VoiceSelect from '#lib/components/VoiceSelect.svelte';
  import CorpusPack from '#lib/components/editor/CorpusPack.svelte';
  import WaveformCanvas from '#lib/components/editor/WaveformCanvas.svelte';

  let gain = $state(1);
  let zoom = $state(1.5);

  let sources = $state<CorpusSource[]>([]);
  let sourcesLoading = $state(false);
  let sourceId = $state<number | null>(null);

  let clips = $state<CorpusClip[]>([]);
  let clipsLoading = $state(false);
  let search = $state('');

  let selected = $state<CorpusClip | null>(null);
  let wWord = $state('');
  let wStart = $state<string | number>('');
  let wEnd = $state<string | number>('');

  let aWord = $state('');
  let aStart = $state<string | number>('');
  let aEnd = $state<string | number>('');

  let playhead = $state(0);
  let playStop = $state<number | null>(null);
  let pendingSeek = $state<number | null>(null);
  let videoEl = $state<HTMLVideoElement>();

  let busy = $state(false);
  let status = $state('');
  let statusKind = $state<'ok' | 'err' | ''>('');

  let showDiagnostics = $state(false);
  let diagLoading = $state(false);
  let diagError = $state('');
  let diagnostics = $state<CorpusDiagnostics | null>(null);

  const current = $derived($corpora.find((c) => c.name === $selectedVoice) ?? $corpora[0]);
  const corpusName = $derived(current?.name ?? '');
  const counts = $derived(
    current
      ? `${current.clips.toLocaleString()} clips · ${current.words.toLocaleString()} words · ${current.sources.toLocaleString()} videos`
      : ''
  );
  const mediaSrc = $derived(corpusName && sourceId !== null ? api.corpora.mediaUrl(corpusName, sourceId) : undefined);

  const filteredClips = $derived.by(() => {
    const q = search.trim().toLowerCase();
    if (!q) return clips;
    return clips.filter((c) => c.word.toLowerCase().includes(q));
  });

  function parseTime(v: string | number): number | null {
    if (v === '' || v === null || v === undefined) return null;
    const n = typeof v === 'number' ? v : Number(v);
    return Number.isFinite(n) ? n : null;
  }

  const selStartNum = $derived(parseTime(wStart));
  const selEndNum = $derived(parseTime(wEnd));
  const addStartNum = $derived(parseTime(aStart));
  const addEndNum = $derived(parseTime(aEnd));

  function setStatus(msg: string, kind: 'ok' | 'err' | '' = '') {
    status = msg;
    statusKind = kind;
  }

  function clearSelection() {
    selected = null;
    wWord = '';
    wStart = '';
    wEnd = '';
    playStop = null;
  }

  function resetCorpusState() {
    sources = [];
    sourceId = null;
    clips = [];
    search = '';
    clearSelection();
    aWord = '';
    aStart = '';
    aEnd = '';
    playhead = 0;
    pendingSeek = null;
    showDiagnostics = false;
    diagnostics = null;
    diagError = '';
    setStatus('');
  }

  let sourcesReq = 0;
  let clipsReq = 0;
  let diagReq = 0;

  async function loadSourcesForCorpus(name: string) {
    const req = ++sourcesReq;
    sourcesLoading = true;
    try {
      const list = await api.corpora.sources(name);
      if (req !== sourcesReq || name !== corpusName) return;
      sources = list;
      const firstId = list[0]?.id ?? null;
      sourceId = firstId;
      if (firstId !== null) {
        await loadClipsForSource(name, firstId);
      } else {
        clips = [];
      }
    } catch (e) {
      if (req !== sourcesReq) return;
      setStatus(errorText(e), 'err');
    } finally {
      if (req === sourcesReq) sourcesLoading = false;
    }
  }

  async function loadClipsForSource(name: string, sid: number) {
    const req = ++clipsReq;
    clipsLoading = true;
    try {
      const list = await api.corpora.clips(name, { source_id: sid, kind: 'all', limit: 2000 });
      if (req !== clipsReq || name !== corpusName || sid !== sourceId) return;
      clips = list;
    } catch (e) {
      if (req !== clipsReq) return;
      clips = [];
      setStatus(errorText(e), 'err');
    } finally {
      if (req === clipsReq) clipsLoading = false;
    }
  }

  let activeCorpus = '';
  $effect(() => {
    const name = corpusName;
    if (name === activeCorpus) return;
    activeCorpus = name;
    resetCorpusState();
    if (name) {
      void loadSourcesForCorpus(name);
    }
  });

  function handleSourceChange(e: Event & { currentTarget: HTMLSelectElement }) {
    const raw = e.currentTarget.value;
    const nextId = raw === '' ? null : Number(raw);
    if (nextId === sourceId) return;
    sourceId = nextId;
    clearSelection();
    aStart = '';
    aEnd = '';
    playhead = 0;
    pendingSeek = null;
    clips = [];
    setStatus('');
    if (corpusName && nextId !== null) {
      void loadClipsForSource(corpusName, nextId);
    }
  }

  function seekVideo(time: number) {
    const t = Math.max(0, time);
    playhead = t;
    if (!videoEl) return;
    if (videoEl.readyState >= 1) {
      pendingSeek = null;
      videoEl.currentTime = t;
    } else {
      pendingSeek = t;
    }
  }

  function handleLoadedMetadata() {
    if (!videoEl || pendingSeek === null) return;
    const t = pendingSeek;
    pendingSeek = null;
    videoEl.currentTime = t;
    if (playStop !== null) {
      void videoEl.play().catch(() => {
        playStop = null;
      });
    }
  }

  function handleTimeUpdate() {
    if (!videoEl) return;
    playhead = videoEl.currentTime;
    if (playStop !== null && videoEl.currentTime >= playStop) {
      videoEl.pause();
      playStop = null;
    }
  }

  function isSelected(c: CorpusClip): boolean {
    return selected !== null && selected.id === c.id && selected.kind === c.kind;
  }

  function selectClip(c: CorpusClip) {
    selected = c;
    wWord = c.word;
    wStart = c.start_time.toFixed(3);
    wEnd = c.end_time.toFixed(3);
    playStop = null;
    seekVideo(c.start_time);
  }

  function updateSelectedSpan(start: number, end: number) {
    wStart = start.toFixed(3);
    wEnd = end.toFixed(3);
  }

  function updateAddSpan(start: number, end: number) {
    aStart = start.toFixed(3);
    aEnd = end.toFixed(3);
  }

  function nudgeStart(delta: number) {
    if (!selected) return;
    const curStart = selStartNum ?? selected.start_time;
    const curEnd = selEndNum ?? selected.end_time;
    const maxStart = Math.max(0, curEnd - 0.005);
    const next = Math.max(0, Math.min(maxStart, Math.round((curStart + delta) * 1000) / 1000));
    wStart = next.toFixed(3);
  }

  function nudgeEnd(delta: number) {
    if (!selected) return;
    const curStart = selStartNum ?? selected.start_time;
    const curEnd = selEndNum ?? selected.end_time;
    const minEnd = curStart + 0.005;
    const next = Math.max(minEnd, Math.round((curEnd + delta) * 1000) / 1000);
    wEnd = next.toFixed(3);
  }

  function playSelected() {
    if (!selected || sourceId === null || !videoEl) return;
    const start = selStartNum;
    const end = selEndNum;
    if (start === null || end === null || start < 0 || start >= end) {
      setStatus('enter valid start and end times (0 ≤ start < end)', 'err');
      return;
    }
    playStop = end;
    if (videoEl.readyState >= 1) {
      pendingSeek = null;
      videoEl.currentTime = start;
      playhead = start;
      void videoEl.play().catch(() => {
        playStop = null;
      });
    } else {
      pendingSeek = start;
    }
  }

  async function saveSelected() {
    if (!corpusName || !selected || !$can('corpus.edit') || busy) return;
    const word = wWord.trim();
    const start = selStartNum;
    const end = selEndNum;
    if (!word) {
      setStatus('word cannot be empty', 'err');
      return;
    }
    if (start === null || end === null || start < 0 || start >= end) {
      setStatus('invalid timings: require 0 ≤ start < end', 'err');
      return;
    }

    busy = true;
    setStatus('saving…');
    try {
      const updated = await api.corpora.updateClip(corpusName, selected.id, {
        kind: selected.kind,
        word,
        start_time: start,
        end_time: end
      });
      clips = clips.map((c) => (c.id === updated.id && c.kind === updated.kind ? updated : c));
      selected = updated;
      wWord = updated.word;
      wStart = updated.start_time.toFixed(3);
      wEnd = updated.end_time.toFixed(3);
      await loadCorpora();
      setStatus(`saved “${updated.word}”`, 'ok');
    } catch (e) {
      setStatus(errorText(e), 'err');
    } finally {
      busy = false;
    }
  }

  async function deleteSelected() {
    if (!corpusName || !selected || !$can('corpus.edit') || busy) return;
    const target = selected;
    if (!confirm(`Delete ${target.kind} “${target.word}” (${target.start_time.toFixed(3)}s–${target.end_time.toFixed(3)}s)?`)) {
      return;
    }

    busy = true;
    setStatus('deleting…');
    try {
      await api.corpora.deleteClip(corpusName, target.id, target.kind);
      clips = clips.filter((c) => !(c.id === target.id && c.kind === target.kind));
      sources = sources.map((s) =>
        s.id === target.source_id
          ? {
              ...s,
              clips: Math.max(0, s.clips - (target.kind === 'word' ? 1 : 0)),
              noises: Math.max(0, s.noises - (target.kind === 'noise' ? 1 : 0))
            }
          : s
      );
      clearSelection();
      await loadCorpora();
      setStatus(`deleted “${target.word}”`, 'ok');
    } catch (e) {
      setStatus(errorText(e), 'err');
    } finally {
      busy = false;
    }
  }

  async function addMissing(kind: 'word' | 'noise') {
    if (!corpusName || sourceId === null || !$can('corpus.edit') || busy) return;
    const word = aWord.trim();
    const start = addStartNum;
    const end = addEndNum;
    if (!word) {
      setStatus('enter a word or noise label first', 'err');
      return;
    }
    if (start === null || end === null || start < 0 || start >= end) {
      setStatus('mark a valid span on the waveform or enter start < end', 'err');
      return;
    }

    busy = true;
    setStatus(`adding ${kind}…`);
    try {
      const created = await api.corpora.addClip(corpusName, {
        source_id: sourceId,
        kind,
        word,
        start_time: start,
        end_time: end
      });
      clips = [...clips, created].sort((a, b) => a.start_time - b.start_time);
      sources = sources.map((s) =>
        s.id === created.source_id
          ? {
              ...s,
              clips: s.clips + (created.kind === 'word' ? 1 : 0),
              noises: s.noises + (created.kind === 'noise' ? 1 : 0)
            }
          : s
      );
      selectClip(created);
      aWord = '';
      aStart = '';
      aEnd = '';
      await loadCorpora();
      setStatus(`added ${kind} “${created.word}”`, 'ok');
    } catch (e) {
      setStatus(errorText(e), 'err');
    } finally {
      busy = false;
    }
  }

  async function loadDiagnostics() {
    if (!corpusName) return;
    const req = ++diagReq;
    diagLoading = true;
    diagError = '';
    try {
      const d = await api.corpora.diagnostics(corpusName);
      if (req !== diagReq) return;
      diagnostics = d;
    } catch (e) {
      if (req !== diagReq) return;
      diagError = errorText(e);
    } finally {
      if (req === diagReq) diagLoading = false;
    }
  }

  function toggleDiagnostics() {
    if (!corpusName) return;
    showDiagnostics = !showDiagnostics;
    if (showDiagnostics) {
      void loadDiagnostics();
    }
  }
</script>

<svelte:head><title>corpus editor · YTP Machine</title></svelte:head>

<TopBar>
  <VoiceSelect title="Which voice to edit." />
</TopBar>
<div class="subbar">
  <span class="title">corpus editor</span>
  <select
    title="Which video"
    disabled={!corpusName || sources.length === 0}
    value={sourceId ?? ''}
    onchange={handleSourceChange}
  >
    {#if sourcesLoading}
      <option value="">loading videos…</option>
    {:else if sources.length === 0}
      <option value="">no videos loaded</option>
    {:else}
      {#each sources as s (s.id)}
        <option value={s.id}>{s.title || s.file} ({s.clips} clips)</option>
      {/each}
    {/if}
  </select>
  <span class="muted">{counts}</span>
  <button
    type="button"
    class="ghost diag"
    class:active={showDiagnostics}
    disabled={!corpusName}
    onclick={toggleDiagnostics}
    title="Check corpus health and view diagnostic metrics"
  >
    health &amp; diagnostics
  </button>
  <span class="grow"></span>
  <CorpusPack />
</div>

<div class="page">
  {#if showDiagnostics}
    <div class="panel diag-panel" style="margin-bottom:1rem">
      <div class="diag-head">
        <h2>Health &amp; diagnostics — {corpusName}</h2>
        <div class="diag-actions">
          <button type="button" class="ghost" disabled={diagLoading} onclick={loadDiagnostics}>
            {diagLoading ? 'checking…' : 'refresh'}
          </button>
          <button type="button" class="ghost" onclick={() => (showDiagnostics = false)}>close</button>
        </div>
      </div>

      {#if diagError}
        <div class="err">{diagError}</div>
      {:else if diagLoading && !diagnostics}
        <div class="hint">Checking corpus health…</div>
      {:else if diagnostics}
        <div class="diag-grid">
          <div class="stat"><span class="k">clips</span><b>{diagnostics.clips.toLocaleString()}</b></div>
          <div class="stat"><span class="k">words</span><b>{diagnostics.words.toLocaleString()}</b></div>
          <div class="stat"><span class="k">noises</span><b>{diagnostics.noises.toLocaleString()}</b></div>
          <div class="stat"><span class="k">sources</span><b>{diagnostics.sources.toLocaleString()}</b></div>
          <div class="stat"><span class="k">edited</span><b>{diagnostics.edited.toLocaleString()}</b></div>
          <div class="stat"><span class="k">recipes</span><b>{diagnostics.recipes.toLocaleString()}</b></div>
          <div class="stat"><span class="k">boundary reports</span><b>{diagnostics.boundary_reports.toLocaleString()}</b></div>
          <div class="stat">
            <span class="k">invalid clips</span>
            <b class:bad-num={diagnostics.invalid_clips > 0}>{diagnostics.invalid_clips.toLocaleString()}</b>
          </div>
        </div>
        <div class="missing">
          <span class="k">missing files:</span>
          {#if diagnostics.missing_files.length === 0}
            <span class="tag good">none</span>
          {:else}
            <span class="tag bad">{diagnostics.missing_files.length} missing</span>
            <ul class="missing-list">
              {#each diagnostics.missing_files as file (file)}
                <li><code>{file}</code></li>
              {/each}
            </ul>
          {/if}
        </div>
      {/if}
    </div>
  {/if}

  <div class="layout">
    <div>
      <div class="panel" style="margin-bottom:1rem">
        <!-- svelte-ignore a11y_media_has_caption -->
        <video
          src={mediaSrc}
          controls
          preload="metadata"
          bind:this={videoEl}
          onloadedmetadata={handleLoadedMetadata}
          ontimeupdate={handleTimeUpdate}
          onseeked={handleTimeUpdate}
          onpause={() => (playStop = null)}
        ></video>
        <div class="tools">
          <label>
            gain
            <input
              type="range"
              min="1"
              max="40"
              step="0.5"
              bind:value={gain}
              style="--p:{((gain - 1) / 39) * 100}%"
            />
            <span class="val">{gain.toFixed(1)}x</span>
          </label>
          <label>
            zoom
            <input
              type="range"
              min="0.15"
              max="3"
              step="0.05"
              bind:value={zoom}
              style="--p:{((zoom - 0.15) / 2.85) * 100}%"
            />
            <span class="val">{zoom.toFixed(2)}s</span>
          </label>
          <span class="grow2">
            <button type="button" disabled={!selected || sourceId === null} onclick={playSelected}>▶ play</button>
            <button
              type="button"
              class="primary"
              disabled={!$can('corpus.edit') || !selected || busy}
              title={!$can('corpus.edit') ? 'Requires corpus.edit permission' : ''}
              onclick={saveSelected}
            >
              save
            </button>
          </span>
        </div>

        <WaveformCanvas
          {corpusName}
          {sourceId}
          {zoom}
          {gain}
          {playhead}
          {clips}
          {selected}
          selStart={selStartNum}
          selEnd={selEndNum}
          addStart={addStartNum}
          addEnd={addEndNum}
          onUpdateSelectedSpan={updateSelectedSpan}
          onUpdateAddSpan={updateAddSpan}
          onSeek={(t) => {
            playStop = null;
            seekVideo(t);
          }}
          onZoomChange={(z) => (zoom = z)}
        />

        <div class="hint">
          <b>Gain</b> amplifies quiet audio so you can see where a sound really starts and stops; <b>zoom</b> narrows the window around the word.
          <b>Drag the yellow edges</b> to move this word's boundaries, or <b>drag anywhere else</b> to mark out a new clip and name it on the right.
          <b>Click</b> to seek, <b>Ctrl+scroll</b> zooms. Grey lines are neighbouring words, green is the playhead.
        </div>
      </div>

      <div class="panel">
        <div class="transcript-head">
          <h2>Transcript — click a word to edit it</h2>
          <div class="transcript-filter">
            <input
              type="search"
              bind:value={search}
              placeholder="filter words…"
              aria-label="Filter transcript words"
              disabled={clips.length === 0}
            />
            <span class="muted count">
              {#if search.trim()}
                {filteredClips.length.toLocaleString()} / {clips.length.toLocaleString()}
              {:else}
                {clips.length.toLocaleString()} clips
              {/if}
            </span>
          </div>
        </div>
        <div class="words">
          {#if clipsLoading}
            <span class="hint">Loading transcript…</span>
          {:else if !corpusName || sourceId === null}
            <span class="hint">Select a corpus and video to browse the transcript.</span>
          {:else if filteredClips.length === 0}
            <span class="hint">{clips.length ? 'No clips match that filter.' : 'No clips in this video yet.'}</span>
          {:else}
            {#each filteredClips as c (`${c.kind}:${c.id}`)}
              <button
                type="button"
                class="word-btn"
                class:selected={isSelected(c)}
                class:edited={c.edited}
                class:noise={c.kind === 'noise'}
                onclick={() => selectClip(c)}
                title="{c.kind} · {c.start_time.toFixed(3)}s – {c.end_time.toFixed(3)}s"
              >
                <span>{c.word}</span>
                {#if c.kind === 'noise'}<span class="badge noise-tag">noise</span>{/if}
                {#if c.edited}<span class="badge edited-tag">edited</span>{/if}
              </button>
            {/each}
          {/if}
        </div>
      </div>
    </div>

    <div class="panel side">
      <div class="side-head">
        <h2>Selected</h2>
        {#if selected}
          <button type="button" class="linkish" onclick={clearSelection}>clear</button>
        {/if}
      </div>
      <div class="row">
        <label for="w-word">word</label>
        <input id="w-word" bind:value={wWord} disabled={!selected} />
      </div>
      <div class="row">
        <label for="w-start">start</label>
        <input id="w-start" type="number" step="0.005" min="0" bind:value={wStart} disabled={!selected} />
        <span class="nudge">
          <button type="button" disabled={!selected} onclick={() => nudgeStart(-0.05)}>−50</button>
          <button type="button" disabled={!selected} onclick={() => nudgeStart(-0.01)}>−10</button>
          <button type="button" disabled={!selected} onclick={() => nudgeStart(0.01)}>+10</button>
          <button type="button" disabled={!selected} onclick={() => nudgeStart(0.05)}>+50</button>
        </span>
      </div>
      <div class="row">
        <label for="w-end">end</label>
        <input id="w-end" type="number" step="0.005" min="0" bind:value={wEnd} disabled={!selected} />
        <span class="nudge">
          <button type="button" disabled={!selected} onclick={() => nudgeEnd(-0.05)}>−50</button>
          <button type="button" disabled={!selected} onclick={() => nudgeEnd(-0.01)}>−10</button>
          <button type="button" disabled={!selected} onclick={() => nudgeEnd(0.01)}>+10</button>
          <button type="button" disabled={!selected} onclick={() => nudgeEnd(0.05)}>+50</button>
        </span>
      </div>

      {#if selected}
        <div class="row selected-actions">
          <span class="meta">
            {selected.kind} #{selected.id}
            {#if selStartNum !== null && selEndNum !== null && selEndNum > selStartNum}
              · {(selEndNum - selStartNum).toFixed(3)}s
            {/if}
          </span>
          <button
            type="button"
            class="danger"
            disabled={!$can('corpus.edit') || busy}
            title={!$can('corpus.edit') ? 'Requires corpus.edit permission' : 'Delete this clip'}
            onclick={deleteSelected}
          >
            delete
          </button>
        </div>
      {:else}
        <div class="meta">Nothing selected — the waveform follows the video, so you can scrub to a gap and drag out a clip the transcription missed.</div>
      {/if}

      <h2 style="margin-top:1.2rem">Add a missing word</h2>
      <div class="row">
        <label for="a-word">word</label>
        <input id="a-word" bind:value={aWord} placeholder="what was said" />
      </div>
      <div class="row">
        <label for="a-start">start</label>
        <input id="a-start" type="number" step="0.005" min="0" bind:value={aStart} placeholder="drag or type (s)" />
      </div>
      <div class="row">
        <label for="a-end">end</label>
        <input id="a-end" type="number" step="0.005" min="0" bind:value={aEnd} placeholder="drag or type (s)" />
      </div>
      <div class="row">
        <button
          type="button"
          style="flex:1"
          disabled={!$can('corpus.edit') || sourceId === null || busy}
          title={!$can('corpus.edit') ? 'Requires corpus.edit permission' : ''}
          onclick={() => addMissing('word')}
        >
          add word
        </button>
        <button
          type="button"
          style="flex:1"
          disabled={!$can('corpus.edit') || sourceId === null || busy}
          title={!$can('corpus.edit') ? 'Requires corpus.edit permission' : 'A click, spew, hum or other non-verbal sound. Whisper cannot hear these at all.'}
          onclick={() => addMissing('noise')}
        >
          add noise
        </button>
      </div>

      <div class="status" class:ok={statusKind === 'ok'} class:err={statusKind === 'err'} role="status">{status}</div>
      <div class="hint" style="margin-top:.8rem">
        Edits apply immediately — the generator drops its cache on every change, so the next sentence uses the new timings. Nothing is written to the videos themselves, only to the corpus database.
      </div>
    </div>
  </div>
</div>

<style>
  .page { width: min(1400px, 100% - 2rem); margin: 1rem auto 3rem; font-size: 13px; }
  .layout { display: grid; grid-template-columns: minmax(0, 1fr) 23rem; gap: 1rem; align-items: start; }
  @media (max-width: 900px) { .layout { grid-template-columns: minmax(0, 1fr); } }
  .diag { padding: .28rem .65rem; font-size: .75rem; border-radius: 7px; color: var(--text); margin-left: .4rem; }
  .diag.active { border-color: var(--yellow); color: var(--yellow); }

  .diag-head { display: flex; align-items: center; justify-content: space-between; gap: .75rem; margin-bottom: .75rem; }
  .diag-head h2 { margin-bottom: 0; }
  .diag-actions { display: flex; gap: .4rem; }
  .diag-actions .ghost { padding: .22rem .6rem; font-size: .72rem; }
  .diag-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(8.5rem, 1fr)); gap: .5rem; margin-bottom: .75rem; }
  .stat { background: var(--raised); border: 1px solid var(--line); border-radius: 8px; padding: .45rem .6rem; display: flex; flex-direction: column; gap: .15rem; }
  .stat .k, .missing .k { font-size: .68rem; color: var(--dim); text-transform: uppercase; letter-spacing: .5px; }
  .stat b { font-size: .95rem; font-weight: 500; font-variant-numeric: tabular-nums; }
  .bad-num { color: var(--red); }
  .missing { display: flex; align-items: center; gap: .5rem; flex-wrap: wrap; }
  .missing-list { list-style: none; display: flex; flex-wrap: wrap; gap: .35rem; width: 100%; margin-top: .25rem; }
  .missing-list code { background: var(--raised); border: 1px solid #5a1f1f; color: var(--red); padding: .15rem .45rem; border-radius: 6px; font-size: .72rem; }

  video { width: 100%; max-height: 42vh; min-height: 8rem; background: #000; border-radius: 8px; display: block; }
  .hint { margin-top: .5rem; }

  .tools { display: flex; gap: 1.1rem; align-items: center; flex-wrap: wrap; margin: .75rem 0 .5rem; }
  .tools label { color: var(--muted); font-size: .72rem; display: flex; gap: .5rem; align-items: center; }
  .tools input[type='range'] { width: 8.5rem; }
  .val { color: var(--yellow); min-width: 2.8rem; text-align: right; font-variant-numeric: tabular-nums; }
  .grow2 { margin-left: auto; display: flex; gap: .4rem; }

  .transcript-head { display: flex; align-items: center; justify-content: space-between; gap: .75rem; flex-wrap: wrap; margin-bottom: .7rem; }
  .transcript-head h2 { margin-bottom: 0; }
  .transcript-filter { display: flex; align-items: center; gap: .5rem; }
  .transcript-filter input { width: 13rem; max-width: 100%; padding: .28rem .55rem; font-size: .78rem; }
  .transcript-filter .count { font-size: .72rem; color: var(--dim); font-variant-numeric: tabular-nums; }

  .words { display: flex; flex-wrap: wrap; gap: .3rem; max-height: 32vh; overflow-y: auto; padding: .1rem; }
  .word-btn {
    padding: .24rem .5rem; font-size: .76rem; border-radius: 7px; gap: .35rem;
    background: var(--raised); border: 1px solid var(--line-2); color: var(--text);
  }
  .word-btn.noise { border-color: #3d2e5c; color: var(--violet); }
  .word-btn.edited { border-color: #5a4210; }
  .word-btn.selected { background: rgba(255, 229, 0, .16); border-color: var(--yellow); color: var(--yellow); }
  .badge {
    font-size: .62rem; padding: .04rem .32rem; border-radius: 999px;
    border: 1px solid currentColor; opacity: .85; text-transform: uppercase; letter-spacing: .3px;
  }
  .badge.edited-tag { color: var(--amber); }
  .badge.noise-tag { color: var(--violet); }

  .side-head { display: flex; align-items: center; justify-content: space-between; margin-bottom: .75rem; }
  .side-head h2 { margin-bottom: 0; }
  .row { display: flex; gap: .45rem; align-items: center; margin-bottom: .55rem; }
  .row label { color: var(--muted); width: 3.6rem; flex: none; font-size: .75rem; }
  .row input { flex: 1; min-width: 0; }
  .nudge { display: flex; gap: .25rem; }
  .nudge button { padding: .22rem .4rem; font-size: .7rem; border-radius: 6px; }
  .selected-actions { justify-content: space-between; margin-top: .25rem; }
  .meta { color: var(--muted); line-height: 1.7; font-size: .75rem; }
  .status { margin-top: .65rem; min-height: 1.2em; color: var(--muted); }
</style>
