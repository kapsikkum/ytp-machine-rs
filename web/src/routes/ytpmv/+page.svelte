<script lang="ts">
  import { goto } from '$app/navigation';
  import { onDestroy, onMount, untrack } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import { api, ApiError, errorText } from '#lib/api.ts';
  import { can } from '#lib/auth.ts';
  import { corpora, loadCorpora, selectedVoice } from '#lib/voice.ts';
  import { storage } from '#lib/store.ts';
  import { jobEvents, subscribeTopic } from '#lib/ws.ts';
  import type { JobRecord, JobState, MidiEntry, YtpmvReport } from '#lib/types.ts';
  import { fetchSampleInfo, openPreviewStream } from '#lib/ytpmv/extraApi.ts';
  import {
    applySavedProject,
    arrangementSignature,
    fromAnalysis,
    isOnChip,
    loadActiveRender,
    loadLastMidi,
    loadProjects,
    loadRenderHistory,
    resetPartToBase,
    ROLE_TEXT,
    saveActiveRender,
    saveLastMidi,
    saveProjects,
    saveRenderHistory,
    serializeSongState,
    serverParts,
    soundsVoice,
    STAGE_TEXT,
    suggest,
    UndoHistory,
    type ActiveRenderJob,
    type MidiAnalysisExt,
    type Part,
    type RenderHistoryItem,
    type SavedSongOptions,
    type SavedSongProject,
    type Song
  } from '#lib/ytpmv/model.ts';
  import * as player from '#lib/ytpmv/player.ts';
  import TopBar from '#lib/components/TopBar.svelte';
  import ExportDialog from '#lib/components/ExportDialog.svelte';
  import MidiImport from '#lib/components/ytpmv/MidiImport.svelte';
  import MidiLibrary from '#lib/components/ytpmv/MidiLibrary.svelte';
  import Timeline from '#lib/components/ytpmv/Timeline.svelte';
  import InstrumentPopover from '#lib/components/ytpmv/InstrumentPopover.svelte';
  import SimpleView from '#lib/components/ytpmv/SimpleView.svelte';
  import SongBar from '#lib/components/ytpmv/SongBar.svelte';
  import SoundDefaults from '#lib/components/ytpmv/SoundDefaults.svelte';
  import TransportBar from '#lib/components/ytpmv/TransportBar.svelte';
  import TrackInspector from '#lib/components/ytpmv/TrackInspector.svelte';
  import SongOptions, { type RenderOptions } from '#lib/components/ytpmv/SongOptions.svelte';
  import VideoPreview from '#lib/components/ytpmv/VideoPreview.svelte';

  const DEFAULT_O: RenderOptions = {
    len: '0',
    speed: '1',
    transpose: '0',
    vary: 'off',
    balance: true,
    accurate: false,
    jitter: false,
    flip: true,
    flash: true,
    dim: true,
    labels: false,
    draft: false,
    synth: false
  };

  let view = $state<'editor' | 'library'>('library');
  let mode = $state<'advanced' | 'simple'>(storage.get<string>('ytpmv-mode', 'advanced') === 'simple' ? 'simple' : 'advanced');
  let tab = $state<'part' | 'song' | 'video'>('part');
  let song = $state<Song | null>(null);
  let selected = $state<string | null>(null);
  let playhead = $state(0);

  $effect(() => storage.set('ytpmv-mode', mode));

  // Library state
  let entries = $state<MidiEntry[]>([]);
  let libLoading = $state(true);
  let libError = $state('');
  let opening = $state<string | null>(null);
  let uploading = $state(false);
  let uploadStatus = $state('');
  let uploadError = $state(false);

  // Filter & bulk state
  let partSearch = $state('');
  let partFilter = $state<'all' | 'lead' | 'bass' | 'drums' | 'muted' | 'solo'>('all');
  let bulkCorpus = $state('');
  let saveState = $state('');
  const busyParts = new SvelteSet<string>();
  let sampleErrors = $state<Record<string, string>>({});

  // Playback & range state
  let busy = $state<'' | 'mix' | 'part' | 'word'>('');
  let playing = $state(false);
  let paused = $state(false);
  let buffering = $state(false);
  let loop = $state(false);
  let volume = $state(player.getVolume());
  let muted = $state(player.isMuted());
  let status = $state('');
  let statusError = $state(false);
  let useRange = $state(false);
  let rangeStart = $state(0);
  let rangeLength = $state(10);
  let playToken = 0;
  let mixFrom = 0;
  let mixDuration = 0;
  let mixSig = '';

  // Instrument popover state
  let popoverPartId = $state<string | null>(null);
  let popoverAnchor = $state<HTMLElement | null>(null);

  // Rendering & history state
  let rendering = $state(false);
  let renderStatus = $state('');
  let renderError = $state(false);
  let reconnectAvailable = $state(false);
  let jobId = $state<string | null>(null);
  let job = $state<JobRecord | null>(null);
  let exporting = $state(false);
  let activeRenderMeta = $state<ActiveRenderJob | null>(loadActiveRender());
  let renderHistory = $state<RenderHistoryItem[]>(loadRenderHistory());
  let lastResult = $state<RenderHistoryItem | null>(null);
  let videoMissingMsg = $state('');

  // Song options
  let chip = $state('');
  let layout = $state('classic');
  let fit = $state('contain');
  let center = $state(true);
  let o = $state<RenderOptions>({ ...DEFAULT_O });

  // Synth chip auto-switching memory
  let chipWithVoice: string | null = null;
  let chipForced: string | null = null;
  let prevSynth = false;

  // Undo / redo
  const undoHistory = new UndoHistory(30);
  let canUndo = $state(false);
  let canRedo = $state(false);
  let batchEdit = false;

  // Timers & request tokens
  let ctl: AbortController | null = null;
  let pollTimer: ReturnType<typeof setInterval> | undefined;
  const typingTimers = new Map<string, ReturnType<typeof setTimeout>>();
  const sampleSeq = new Map<string, number>();

  const filteredParts = $derived.by(() => {
    if (!song) return [];
    const q = partSearch.trim().toLowerCase();
    return song.parts.filter((p) => {
      const hay = `${p.instrument} ${ROLE_TEXT[p.role] || p.role} ${p.text} ${p.corpus || $selectedVoice}`.toLowerCase();
      if (q && !hay.includes(q)) return false;
      if (partFilter === 'muted') return p.mute;
      if (partFilter === 'solo') return p.solo;
      if (partFilter === 'drums') return p.isDrums;
      if (partFilter !== 'all') return p.role === partFilter;
      return true;
    });
  });

  const part = $derived(song?.parts.find((p) => p.id === selected));
  const popoverPart = $derived(song?.parts.find((p) => p.id === popoverPartId));
  const soloCount = $derived(song ? song.parts.filter((p) => p.solo).length : 0);
  const report = $derived(job?.kind === 'ytpmv' ? (job.report as unknown as YtpmvReport | undefined) : undefined);

  function renderOptions(): Record<string, unknown> {
    const len = Number(o.len);
    return {
      ...(len > 0 ? { max_seconds: len } : {}),
      speed: Number(o.speed),
      transpose: Number(o.transpose),
      vary: o.vary,
      balance: o.balance,
      accurate: o.accurate,
      jitter: o.jitter,
      flip: o.flip,
      flash: o.flash,
      dim: o.dim,
      labels: o.labels,
      draft: o.draft,
      synth: o.synth,
      ...(chip ? { chip } : {}),
      layout,
      media_fit: fit,
      center_tiles: center,
      tile_order: song?.tile_order ?? []
    };
  }

  function currentSavedOptions(): SavedSongOptions {
    return {
      chip,
      layout,
      fit,
      center,
      tile_order: [...(song?.tile_order ?? [])],
      len: o.len,
      speed: o.speed,
      transpose: o.transpose,
      vary: o.vary,
      balance: o.balance,
      accurate: o.accurate,
      jitter: o.jitter,
      flip: o.flip,
      flash: o.flash,
      dim: o.dim,
      labels: o.labels,
      draft: o.draft,
      synth: o.synth
    };
  }

  function applySavedOptions(opts: Partial<SavedSongOptions> | undefined): void {
    chip = opts?.chip ?? '';
    layout = opts?.layout ?? 'classic';
    fit = opts?.fit ?? 'contain';
    center = opts?.center ?? true;
    o = {
      len: opts?.len ?? DEFAULT_O.len,
      speed: opts?.speed ?? DEFAULT_O.speed,
      transpose: opts?.transpose ?? DEFAULT_O.transpose,
      vary: opts?.vary ?? DEFAULT_O.vary,
      balance: opts?.balance ?? DEFAULT_O.balance,
      accurate: opts?.accurate ?? DEFAULT_O.accurate,
      jitter: opts?.jitter ?? DEFAULT_O.jitter,
      flip: opts?.flip ?? DEFAULT_O.flip,
      flash: opts?.flash ?? DEFAULT_O.flash,
      dim: opts?.dim ?? DEFAULT_O.dim,
      labels: opts?.labels ?? DEFAULT_O.labels,
      draft: opts?.draft ?? DEFAULT_O.draft,
      synth: opts?.synth ?? DEFAULT_O.synth
    };
    prevSynth = o.synth;
    chipWithVoice = null;
    chipForced = null;
    if (o.synth && soundsVoice(chip)) {
      chip = chip ? chip.replace(/-voice$/, '') || 'md' : 'md';
    }
  }

  const currentSignature = $derived.by(() => {
    if (!song) return '';
    return arrangementSignature(
      { ...renderOptions(), midiId: song.midiId },
      serverParts(song, { chip, synth: o.synth, defaultVoice: $selectedVoice, applySolo: false })
    );
  });

  const currentPlaySig = $derived.by(() => {
    if (!song) return '';
    return arrangementSignature(
      { ...renderOptions(), midiId: song.midiId },
      serverParts(song, { chip, synth: o.synth, defaultVoice: $selectedVoice, applySolo: true })
    );
  });

  const resultState = $derived.by(() => {
    if (!lastResult) return { text: '', stale: false };
    const sameSong = Boolean(song && lastResult.meta.midiId === song.midiId);
    const stale = !sameSong || lastResult.meta.signature !== currentSignature;
    const text = stale
      ? `Saved render: ${lastResult.meta.title} — ${sameSong ? 'settings have changed since this render' : 'from another song'}`
      : `Saved render matches this arrangement: ${lastResult.meta.title}`;
    return { text, stale };
  });

  const fail = (e: unknown) => {
    if (e instanceof DOMException && e.name === 'AbortError') return '';
    return errorText(e);
  };

  function syncUndoFlags(): void {
    canUndo = undoHistory.canUndo && busyParts.size === 0;
    canRedo = undoHistory.canRedo && busyParts.size === 0;
  }

  function saveProjectNow(): void {
    if (!song || batchEdit || busyParts.size > 0) return;
    const projects = loadProjects();
    projects[song.midiId] = serializeSongState(song, $selectedVoice, currentSavedOptions());
    const ok = saveProjects(projects);
    saveLastMidi(song.midiId);
    saveState = ok ? 'saved on this device' : 'device storage unavailable — keep this tab open';
  }

  let liveRestartTimer: ReturnType<typeof setTimeout> | undefined;
  let voiceRefreshing = false;
  let voiceRefreshFailed = false;

  function cancelLiveRestart(): void {
    if (liveRestartTimer !== undefined) {
      clearTimeout(liveRestartTimer);
      liveRestartTimer = undefined;
    }
  }

  function scheduleLiveRestart(): void {
    cancelLiveRestart();
    if (!song || (!playing && busy !== 'mix') || paused || busy === 'part') return;
    const pendingVoiceRefresh =
      !o.synth &&
      Boolean($selectedVoice) &&
      (voiceRefreshing || (song.analysis.corpus !== $selectedVoice && !voiceRefreshFailed));
    if (pendingVoiceRefresh) return;
    liveRestartTimer = setTimeout(() => {
      liveRestartTimer = undefined;
      if (!song || (!playing && busy !== 'mix') || paused || busy === 'part') return;
      const stillPending =
        !o.synth &&
        Boolean($selectedVoice) &&
        (voiceRefreshing || (song.analysis.corpus !== $selectedVoice && !voiceRefreshFailed));
      if (stillPending) return;
      mixSig = '';
      playMix(effectiveRangeForStart(playhead));
    }, 60);
  }

  function recordChange(editKey = '', stopAudio = true): void {
    if (!song || batchEdit) return;
    if (stopAudio && busy !== 'part') {
      mixSig = '';
      if ((playing || busy === 'mix') && !paused) {
        scheduleLiveRestart();
      }
    }
    const snap = JSON.stringify(serializeSongState(song, $selectedVoice, currentSavedOptions()));
    undoHistory.record(snap, editKey);
    syncUndoFlags();
    saveProjectNow();
  }

  const sampledParts = new Set<string>();

  function refreshSelectedSample(): void {
    const p = part;
    if (!song || o.synth || !p) return;
    sampledParts.add(p.id);
    if (p.corpus) {
      void changePartCorpus(p.id, p.corpus, true);
    } else if (p.text.trim()) {
      void refreshSample(p);
    }
  }

  $effect(() => {
    const p = part;
    const synth = o.synth;
    untrack(() => {
      if (!song || synth || !p || sampledParts.has(p.id)) return;
      refreshSelectedSample();
    });
  });

  // Handle o.synth toggles cleanly (auto-switching -voice chips)
  $effect(() => {
    const on = o.synth;
    if (on === prevSynth) return;
    prevSynth = on;
    untrack(() => {
      if (on && soundsVoice(chip)) {
        chipWithVoice = chip;
        chip = chip ? chip.replace(/-voice$/, '') || 'md' : 'md';
        chipForced = chip;
      } else if (!on && chipWithVoice !== null) {
        if (chip === chipForced) chip = chipWithVoice;
        chipWithVoice = null;
        chipForced = null;
      }
      if (song) {
        if (on) {
          for (const p of song.parts) {
            if (p.tone && !song.analysis.instruments.synth.includes(p.tone)) p.tone = '';
          }
        } else {
          sampledParts.clear();
          refreshSelectedSample();
        }
        recordChange('opt-synth');
      }
    });
  });

  // ── Library & loading ──────────────────────────────────────────────────────

  async function loadLibrary() {
    libLoading = true;
    try {
      entries = await api.ytpmv.library();
      libError = '';
    } catch (e) {
      libError = errorText(e);
    } finally {
      libLoading = false;
    }
  }

  function show(a: Awaited<ReturnType<typeof api.ytpmv.open>>, saved: SavedSongProject | null = null) {
    stop();
    for (const t of typingTimers.values()) clearTimeout(t);
    typingTimers.clear();
    sampleSeq.clear();
    sampledParts.clear();
    busyParts.clear();
    sampleErrors = {};
    popoverPartId = null;
    popoverAnchor = null;
    suggestedFor = '';
    voiceRefreshing = false;
    voiceRefreshFailed = false;

    const next = fromAnalysis(a);
    batchEdit = true;
    try {
      if (saved) {
        applySavedOptions(saved.options);
        applySavedProject(next, saved);
        if (saved.voice && $corpora.some((c) => c.name === saved.voice)) {
          $selectedVoice = saved.voice;
        }
      } else {
        applySavedOptions(undefined);
      }
      song = next;
      selected = next.parts[0]?.id ?? null;
      playhead = 0;
      useRange = false;
      rangeStart = 0;
      status = '';
      statusError = false;
      videoMissingMsg = '';

      const existingRender = renderHistory.find((item) => item.meta.midiId === next.midiId) ?? null;
      lastResult = existingRender;
      if (!rendering && existingRender) {
        job = null;
        jobId = existingRender.jobId;
      } else if (!rendering) {
        job = null;
        jobId = null;
      }
      view = 'editor';

      const initSnap = JSON.stringify(serializeSongState(next, $selectedVoice, currentSavedOptions()));
      undoHistory.reset(initSnap);
      syncUndoFlags();
    } finally {
      batchEdit = false;
    }

    saveProjectNow();
  }

  async function onfile(file: File) {
    uploading = true;
    uploadError = false;
    uploadStatus = `reading ${file.name} and picking sounds…`;
    try {
      const a = await api.ytpmv.upload(file, $selectedVoice || undefined);
      const saved = loadProjects()[a.midi_id] ?? null;
      show(a, saved);
      uploadStatus = '';
      void loadLibrary();
    } catch (e) {
      uploadStatus = errorText(e);
      uploadError = true;
    } finally {
      uploading = false;
    }
  }

  async function open(id: string) {
    opening = id;
    libError = '';
    try {
      if (song) saveProjectNow();
      const saved = loadProjects()[id] ?? null;
      const voice = saved?.voice && $corpora.some((c) => c.name === saved.voice) ? saved.voice : $selectedVoice;
      const a = await api.ytpmv.open(id, voice || undefined);
      show(a, saved);
    } catch (e) {
      libError = errorText(e);
      if (e instanceof ApiError && e.status === 404) void loadLibrary();
    } finally {
      opening = null;
    }
  }

  async function rename(id: string, title: string) {
    try {
      await api.ytpmv.rename(id, title);
      if (song?.midiId === id) {
        song.title = title;
        saveProjectNow();
      } else {
        const projects = loadProjects();
        if (projects[id]) {
          projects[id].title = title;
          saveProjects(projects);
        }
      }
      libError = '';
      await loadLibrary();
    } catch (e) {
      libError = errorText(e);
    }
  }

  async function remove(id: string) {
    if (!confirm('Delete this MIDI file? Existing renders are kept.')) return;
    try {
      if (song?.midiId === id) stop();
      await api.ytpmv.remove(id);
      const projects = loadProjects();
      delete projects[id];
      saveProjects(projects);
      if (loadLastMidi() === id) saveLastMidi(null);
      if (song?.midiId === id) {
        song = null;
        selected = null;
        popoverPartId = null;
        view = 'library';
      }
      libError = '';
      await loadLibrary();
    } catch (e) {
      libError = errorText(e);
    }
  }

  // Refresh suggestions when default voice changes
  let suggestedFor = '';
  $effect(() => {
    const voice = $selectedVoice;
    untrack(() => {
      if (!song || !voice || song.analysis.corpus === voice || suggestedFor === voice + song.midiId) return;
      suggestedFor = voice + song.midiId;
      const id = song.midiId;
      voiceRefreshing = true;
      voiceRefreshFailed = false;
      status = `finding words in ${voice}…`;
      statusError = false;
      api.ytpmv
        .open(id, voice)
        .then((a) => {
          if (song?.midiId !== id || $selectedVoice !== voice) return;
          voiceRefreshing = false;
          voiceRefreshFailed = false;
          const ext = a as MidiAnalysisExt;
          song.analysis = ext;
          for (const pa of ext.parts) {
            const p = song.parts.find((x) => x.id === pa.id);
            if (!p || p.corpus) continue;
            suggest(p, pa.recommended, pa.settings);
          }
          sampledParts.clear();
          refreshSelectedSample();
          status = '';
          recordChange('page-voice', true);
        })
        .catch((e) => {
          if (song?.midiId !== id || $selectedVoice !== voice) return;
          voiceRefreshing = false;
          voiceRefreshFailed = true;
          suggestedFor = '';
          status = errorText(e);
          statusError = true;
        });
    });
  });

  // ── Sample metadata & corpus switching ─────────────────────────────────────

  async function refreshSample(p: Part): Promise<void> {
    if (!song) return;
    sampledParts.add(p.id);
    const midiId = song.midiId;
    const text = p.text.trim();
    const corpus = p.corpus || $selectedVoice || '';
    const take = p.take;
    const hit = p.isDrums && p.hit ? p.role.split(':')[1] || 'perc' : null;
    const seq = (sampleSeq.get(p.id) ?? 0) + 1;
    sampleSeq.set(p.id, seq);

    const rest = { ...sampleErrors };
    delete rest[p.id];
    sampleErrors = rest;

    if (!text || o.synth) {
      p.pitchInfo = null;
      p.sampleSource = '';
      return;
    }

    try {
      const info = await fetchSampleInfo({ text, take, corpus: corpus || undefined, hit });
      if (song?.midiId !== midiId || sampleSeq.get(p.id) !== seq) return;
      p.pitchInfo = info;
      p.takesCount = Math.max(1, info.takes || 1);
      p.sampleSource = info.source || '';
      if (info.take !== p.take) {
        p.take = info.take;
        if (!batchEdit && (playing || busy === 'mix') && !paused) {
          scheduleLiveRestart();
        }
      }
      saveProjectNow();
    } catch (e) {
      if (song?.midiId !== midiId || sampleSeq.get(p.id) !== seq) return;
      p.pitchInfo = null;
      sampleErrors = { ...sampleErrors, [p.id]: errorText(e) };
    }
  }

  function onTextInput(p: Part): void {
    const prev = typingTimers.get(p.id);
    if (prev) clearTimeout(prev);
    const midiId = song?.midiId;
    typingTimers.set(
      p.id,
      setTimeout(() => {
        typingTimers.delete(p.id);
        if (!song || song.midiId !== midiId) return;
        let unmuted = false;
        if (p.text.trim() && p.mute && !p.base.text) {
          p.mute = false;
          p.visible = true;
          unmuted = true;
        }
        if (unmuted) {
          recordChange(`${p.id}:text-unmute`, true);
        }
        void refreshSample(p);
      }, 450)
    );
  }

  async function changePartCorpus(id: string, choice: string, restore = false): Promise<void> {
    if (!song) return;
    const midiId = song.midiId;
    const p = song.parts.find((x) => x.id === id);
    if (!p) return;
    const voice = choice || $selectedVoice;
    p.corpus = choice;
    sampledParts.add(id);
    if (!voice) return;

    busyParts.add(id);
    syncUndoFlags();
    try {
      const r = await api.ytpmv.part(midiId, id, voice);
      if (song?.midiId !== midiId || p.corpus !== choice) return;
      if (!restore) {
        suggest(p, r.recommended, r.settings);
        recordChange(`corpus:${id}`);
      } else {
        p.alternatives = r.recommended.alternatives ?? p.alternatives;
      }
      if (!o.synth && p.text.trim()) await refreshSample(p);
    } catch (e) {
      if (song?.midiId === midiId) {
        sampleErrors = { ...sampleErrors, [id]: errorText(e) };
      }
    } finally {
      busyParts.delete(id);
      syncUndoFlags();
      saveProjectNow();
    }
  }

  async function applyCorpusToAllVoiceParts(choice: string): Promise<void> {
    if (!song || o.synth) return;
    const voice = choice || $selectedVoice;
    if (!voice) return;
    const targets = song.parts.filter((p, i) => !isOnChip(song!.analysis, song!.analysis.parts[i], p, chip, o.synth));
    if (!targets.length) {
      status = 'No voice parts to update.';
      statusError = false;
      return;
    }
    const midiId = song.midiId;
    let applied = false;
    batchEdit = true;
    for (const p of targets) busyParts.add(p.id);
    syncUndoFlags();
    try {
      const a = (await api.ytpmv.open(midiId, voice)) as MidiAnalysisExt;
      if (song?.midiId !== midiId) return;
      for (const p of targets) {
        p.corpus = choice;
        const pa = a.parts.find((x) => x.id === p.id);
        if (pa) suggest(p, pa.recommended, pa.settings);
      }
      sampledParts.clear();
      refreshSelectedSample();
      applied = true;
    } catch (e) {
      status = errorText(e);
      statusError = true;
    } finally {
      batchEdit = false;
      for (const p of targets) busyParts.delete(p.id);
      syncUndoFlags();
      if (applied && song?.midiId === midiId) recordChange('bulk-corpus');
    }
  }

  function unmuteAll(): void {
    if (!song) return;
    for (const p of song.parts) p.mute = false;
    recordChange('unmute-all');
  }

  function clearSolo(): void {
    if (!song) return;
    const hadSolo = song.parts.some((p) => p.solo);
    for (const p of song.parts) p.solo = false;
    recordChange('clear-solo', hadSolo);
  }

  function resetParts(): void {
    if (!song) return;
    for (const p of song.parts) resetPartToBase(p);
    song.tile_order = song.parts.map((p) => p.id);
    recordChange('reset-parts');
    sampledParts.clear();
    refreshSelectedSample();
  }

  // ── Undo & Redo ────────────────────────────────────────────────────────────

  function restoreFromSnapshot(json: string): void {
    if (!song) return;
    stop();
    for (const t of typingTimers.values()) clearTimeout(t);
    typingTimers.clear();
    const snap = JSON.parse(json) as SavedSongProject;
    batchEdit = true;
    try {
      applySavedOptions(snap.options);
      applySavedProject(song, snap);
      if (snap.voice && $corpora.some((c) => c.name === snap.voice)) {
        $selectedVoice = snap.voice;
      }
    } finally {
      batchEdit = false;
    }
    syncUndoFlags();
    saveProjectNow();
    sampledParts.clear();
    refreshSelectedSample();
  }

  function handleUndo(): void {
    if (busyParts.size > 0) return;
    const prev = undoHistory.undo();
    if (prev) restoreFromSnapshot(prev);
  }

  function handleRedo(): void {
    if (busyParts.size > 0) return;
    const next = undoHistory.redo();
    if (next) restoreFromSnapshot(next);
  }

  function handleWindowKeyDown(e: KeyboardEvent): void {
    if (view !== 'editor' || !song) return;
    if (!(e.ctrlKey || e.metaKey) || e.altKey) return;
    const target = e.target as HTMLElement | null;
    if (target?.closest('input, textarea, select, [contenteditable="true"]')) return;
    const key = e.key.toLowerCase();
    if (key === 'z' && !e.shiftKey) {
      e.preventDefault();
      handleUndo();
    } else if ((key === 'z' && e.shiftKey) || key === 'y') {
      e.preventDefault();
      handleRedo();
    }
  }

  // ── Playback & audition ────────────────────────────────────────────────────

  function songDuration(): number {
    return song ? Math.max(0.001, song.duration / Math.max(0.25, Number(o.speed) || 1)) : 0;
  }

  function effectiveRangeForStart(start: number): { from: number; length: number } | null {
    if (!useRange) return null;
    const end = Math.min(songDuration(), rangeStart + rangeLength);
    if (start < rangeStart || start >= end) return null;
    return { from: start, length: Math.max(0.1, end - start) };
  }

  function stop() {
    cancelLiveRestart();
    ctl?.abort();
    ctl = null;
    playToken++;
    player.stop();
    playing = false;
    paused = false;
    buffering = false;
    busy = '';
    if (status === 'mixing…') status = '';
    mixSig = '';
  }

  function pauseMix() {
    cancelLiveRestart();
    if (!playing) return;
    player.pause();
    playing = false;
    paused = player.isLoaded();
  }

  function resumeMix() {
    if (!player.isLoaded()) {
      paused = false;
      playMix(useRange ? { from: rangeStart, length: rangeLength } : null);
      return;
    }
    playing = true;
    paused = false;
    void player.resume().catch((e) => {
      playing = false;
      paused = false;
      status = fail(e);
      statusError = status !== '';
    });
  }

  function togglePlay() {
    if (busy === 'mix') {
      stop();
    } else if (playing) {
      pauseMix();
    } else if (paused && player.isLoaded() && mixSig === currentPlaySig) {
      resumeMix();
    } else {
      playMix(useRange ? { from: rangeStart, length: rangeLength } : null);
    }
  }

  async function listen(
    what: 'mix' | 'part' | 'word',
    getAudio: (signal: AbortSignal) => Promise<{ blob: Blob; info: { from?: number; duration?: number; problems?: unknown[] } }>,
    follow = false,
    sigForMix = ''
  ): Promise<{ blob: Blob; duration: number } | null> {
    stop();
    const token = playToken;
    ctl = new AbortController();
    busy = what;
    status = what === 'word' ? '' : 'mixing…';
    statusError = false;
    try {
      const { blob, info } = await getAudio(ctl.signal);
      if (token !== playToken) return null;
      busy = '';
      playing = true;
      paused = false;
      const firstProblem = info.problems?.[0];
      status =
        typeof firstProblem === 'string'
          ? firstProblem
          : firstProblem && typeof firstProblem === 'object' && 'name' in firstProblem
            ? `${String((firstProblem as { name?: string }).name)}: ${String((firstProblem as { error?: string }).error ?? '')}`
            : '';
      const from = info.from ?? 0;
      const dur = info.duration ?? 6;
      if (what === 'mix' && sigForMix) {
        mixFrom = from;
        mixDuration = dur;
        mixSig = sigForMix;
      }
      await player.play(
        blob,
        follow ? (t) => (playhead = from + t) : undefined,
        () => {
          if (token === playToken) {
            playing = false;
            paused = false;
          }
        }
      );
      return { blob, duration: dur };
    } catch (e) {
      if (token !== playToken) return null;
      busy = '';
      playing = false;
      paused = false;
      status = fail(e);
      statusError = status !== '';
      return null;
    }
  }

  async function streamMix(s: Song, sig: string, start: number, range: { from: number; length: number } | null): Promise<void> {
    stop();
    const token = playToken;
    const abort = new AbortController();
    ctl = abort;
    busy = 'mix';
    buffering = true;
    status = 'mixing…';
    statusError = false;
    let hadAudio = false;
    let streamFailed = false;
    player.primeAudio();
    try {
      const res = await openPreviewStream(
        {
          midi_id: s.midiId,
          parts: serverParts(s, { chip, synth: o.synth, defaultVoice: $selectedVoice, applySolo: true }),
          options: renderOptions(),
          voice: o.synth ? undefined : $selectedVoice || undefined,
          start,
          seconds: range ? range.length : null
        },
        abort.signal
      );
      if (token !== playToken) return;

      let info: { from?: number; duration?: number; problems?: unknown[] } = {};
      try {
        info = JSON.parse(res.headers.get('x-ytpmv-info') ?? '{}') as typeof info;
      } catch {
        /* header absent or invalid */
      }
      const firstProblem = info.problems?.[0];
      const problemStatus =
        typeof firstProblem === 'string'
          ? firstProblem
          : firstProblem && typeof firstProblem === 'object' && 'name' in firstProblem
            ? `${String((firstProblem as { name?: string }).name)}: ${String((firstProblem as { error?: string }).error ?? '')}`
            : '';

      const from = info.from ?? start;
      const headerDur = Number(res.headers.get('x-stream-duration'));
      const dur =
        info.duration ??
        (Number.isFinite(headerDur) && headerDur > 0
          ? headerDur
          : range
            ? range.length
            : Math.max(0.001, s.duration / Math.max(0.25, Number(o.speed) || 1) - from));

      mixFrom = from;
      mixDuration = dur;
      mixSig = sig;

      await player.playStream(res, {
        onFirstAudio: () => {
          if (token !== playToken) return;
          hadAudio = true;
          busy = '';
          playing = true;
          paused = false;
          buffering = false;
          status = problemStatus;
        },
        onTime: (t) => {
          if (token === playToken) playhead = from + t;
        },
        onBuffering: (b) => {
          if (token === playToken) buffering = b;
        },
        onDone: () => {
          if (token === playToken) {
            playing = false;
            paused = false;
            buffering = false;
            if (busy === 'mix') busy = '';
            queueMicrotask(() => {
              if (token !== playToken || streamFailed || !hadAudio || !loop || !song) return;
              const loopRange = useRange ? { from: rangeStart, length: rangeLength } : null;
              playhead = loopRange ? loopRange.from : 0;
              playMix(loopRange);
            });
          }
        },
        abort
      });
      if (token === playToken && busy === 'mix') {
        busy = '';
        buffering = false;
        if (status === 'mixing…') status = problemStatus;
      }
    } catch (e) {
      streamFailed = true;
      if (token !== playToken) return;
      busy = '';
      playing = false;
      paused = false;
      buffering = false;
      status = fail(e);
      statusError = status !== '';
    }
  }

  function playMix(range: { from: number; length: number } | null) {
    if (!song) return;
    const s = song;
    const sig = currentPlaySig;
    const dur = songDuration();
    let start = range ? range.from : playhead;
    if (!range && start >= dur - 0.05) {
      start = 0;
      playhead = 0;
    }
    if (
      !range &&
      player.isLoaded() &&
      player.isPaused() &&
      mixSig === sig &&
      start >= mixFrom &&
      start <= mixFrom + mixDuration &&
      (Math.abs(start - (mixFrom + player.getCurrentTime())) < 0.15 || player.seekTo(start - mixFrom))
    ) {
      resumeMix();
      return;
    }
    void streamMix(s, sig, start, range);
  }

  function handleSeek(time: number, keepPlaying: boolean, keepRange = false) {
    const dur = songDuration();
    const clamped = Math.min(dur, Math.max(0, time));
    if (!keepRange && useRange) {
      useRange = false;
    }
    playhead = clamped;
    if (player.isLoaded() && mixSig === currentPlaySig && clamped >= mixFrom && clamped <= mixFrom + mixDuration && player.seekTo(clamped - mixFrom)) {
      if (keepPlaying && player.isPaused()) {
        resumeMix();
      }
    } else {
      stop();
      playhead = clamped;
      if (keepPlaying) {
        const range = effectiveRangeForStart(clamped);
        if (useRange && !range) useRange = false;
        playMix(range);
      }
    }
  }

  function handleScrub(time: number) {
    handleSeek(time, playing || busy === 'mix', useRange);
  }

  function handleSkip(delta: number) {
    const dur = songDuration();
    const target = Math.min(dur, Math.max(0, playhead + delta));
    handleSeek(target, playing || busy === 'mix', useRange);
  }

  function handleRestart() {
    const dur = songDuration();
    const target = useRange ? Math.min(dur, Math.max(0, rangeStart)) : 0;
    handleSeek(target, playing || busy === 'mix', useRange);
  }

  function handleToggleLoop() {
    loop = !loop;
  }

  function handleVolumeChange(v: number) {
    player.setVolume(v);
    volume = player.getVolume();
  }

  function handleToggleMute() {
    player.setMuted(!muted);
    muted = player.isMuted();
  }

  function playPart(p: Part): Promise<{ blob: Blob; duration: number } | null> {
    if (!song) return Promise.resolve(null);
    const s = song;
    return listen('part', (signal) =>
      api.ytpmv.previewMix(
        {
          midi_id: s.midiId,
          part_id: p.id,
          parts: serverParts(s, { chip, synth: o.synth, defaultVoice: $selectedVoice, applySolo: false }),
          options: renderOptions(),
          voice: o.synth ? undefined : $selectedVoice || undefined,
          seconds: 6
        },
        signal
      )
    );
  }

  function playWord(p: Part) {
    const text = p.text.trim();
    if (!text) return;
    const hit = p.isDrums && p.hit ? p.role.split(':')[1] || 'perc' : undefined;
    void listen('word', (signal) =>
      api.ytpmv
        .sampleAudio({ text, take: p.take, corpus: p.corpus || $selectedVoice || undefined, hit }, signal)
        .then((r) => ({ blob: r.blob, info: {} }))
    );
  }

  function flag(id: string, f: 'mute' | 'solo') {
    const p = song?.parts.find((x) => x.id === id);
    if (!p) return;
    p[f] = !p[f];
    recordChange(`${id}:${f}`, true);
  }

  // ── Rendering & reconnect ──────────────────────────────────────────────────

  const terminal = (s: JobState) => s === 'done' || s === 'failed' || s === 'cancelled';

  const progress = $derived.by<number | null>(() => {
    if (!rendering) return null;
    const ev = jobId ? $jobEvents[jobId] : undefined;
    return ev ? ev.progress : -1;
  });

  async function refresh(id: string) {
    try {
      const j = await api.jobs.get(id);
      if (id !== jobId) return;
      job = j;
      reconnectAvailable = false;
      if (!terminal(j.state)) {
        if (j.message) renderStatus = j.message;
        return;
      }
      rendering = false;
      clearInterval(pollTimer);
      const finishedMeta = activeRenderMeta;
      activeRenderMeta = null;
      saveActiveRender(null);

      renderError = j.state === 'failed';
      renderStatus = j.state === 'failed' ? (j.error ?? 'failed') : j.state === 'cancelled' ? 'cancelled' : 'done';

      if (j.state === 'done' && j.result_url) {
        // Store into local recent renders list (max 5)
        const rep = j.kind === 'ytpmv' ? (j.report as unknown as YtpmvReport | undefined) : undefined;
        const bits: string[] = [];
        if (rep) bits.push(`${rep.duration.toFixed(1)} s`, `${rep.size[0]}×${rep.size[1]}`);
        if (j.size_bytes !== undefined) bits.push(`${(j.size_bytes / 1048576).toFixed(1)} MB`);
        const item: RenderHistoryItem = {
          jobId: j.id,
          resultUrl: j.result_url ?? api.jobs.resultUrl(j.id),
          meta: {
            midiId: finishedMeta?.midiId ?? song?.midiId ?? '',
            title: finishedMeta?.title ?? song?.title ?? 'ytpmv',
            signature: finishedMeta?.signature ?? currentSignature,
            at: Date.now(),
            summary: bits.join(' · '),
            options: finishedMeta?.options ?? renderOptions(),
            warnings: j.warnings ?? [],
            problems: rep?.problems ?? [],
            report: rep
          }
        };
        renderHistory = [item, ...renderHistory.filter((x) => x.resultUrl !== item.resultUrl)].slice(0, 5);
        saveRenderHistory(renderHistory);
        lastResult = item;
        videoMissingMsg = '';
        if (mode === 'advanced') tab = 'video';
      }
    } catch (e) {
      if (id !== jobId) return;
      if (e instanceof ApiError && e.status === 404) {
        rendering = false;
        reconnectAvailable = false;
        clearInterval(pollTimer);
        activeRenderMeta = null;
        saveActiveRender(null);
        renderError = true;
        renderStatus = 'The server no longer remembers this render. Its last saved export is kept below.';
      } else if (e instanceof ApiError && [401, 403].includes(e.status)) {
        rendering = false;
        clearInterval(pollTimer);
        renderError = true;
        renderStatus = errorText(e);
      } else {
        reconnectAvailable = true;
        renderError = true;
        renderStatus = 'Connection interrupted — render may still be running. Click Reconnect to check.';
      }
    }
  }

  $effect(() => {
    const id = jobId;
    const ev = id ? $jobEvents[id] : undefined;
    if (!id || !ev) return;
    if (!terminal(ev.state)) renderStatus = ev.message ?? ev.state;
    else if (untrack(() => job?.state) !== ev.state) void refresh(id);
  });

  let openingStudio = $state(false);
  async function openInStudio() {
    const activeJobId = job?.id ?? lastResult?.jobId;
    if (!activeJobId) return;
    openingStudio = true;
    try {
      const r = await api.ytpmv.plan({
        midi_id: job?.options?.midi_id ?? lastResult?.meta.midiId ?? song?.midiId,
        parts: job?.options?.parts ?? (song ? serverParts(song, { chip, synth: o.synth, defaultVoice: $selectedVoice, applySolo: false }) : []),
        options: job?.options?.options ?? lastResult?.meta.options ?? renderOptions(),
        voice: job?.voice || $selectedVoice || undefined,
        name: song?.title || lastResult?.meta.title || undefined,
        save: true
      });
      await goto(`/?project=${r.id}`);
    } catch (e) {
      renderError = true;
      renderStatus = errorText(e);
    } finally {
      openingStudio = false;
    }
  }

  async function render() {
    if (!song || busyParts.size > 0) return;
    stop();
    rendering = true;
    renderError = false;
    reconnectAvailable = false;
    renderStatus = 'asking the server…';
    job = null;
    jobId = null;
    exporting = false;
    clearInterval(pollTimer);
    const opts = renderOptions();
    const partsPayload = serverParts(song, { chip, synth: o.synth, defaultVoice: $selectedVoice, applySolo: false });
    const sig = arrangementSignature({ ...opts, midiId: song.midiId }, partsPayload);
    try {
      const r = await api.ytpmv.render({
        midi_id: song.midiId,
        parts: partsPayload,
        options: opts,
        voice: o.synth ? undefined : $selectedVoice || undefined
      });
      jobId = r.job_id;
      activeRenderMeta = {
        jobId: r.job_id,
        midiId: song.midiId,
        title: song.title || 'untitled',
        signature: sig,
        at: Date.now(),
        options: opts
      };
      saveActiveRender(activeRenderMeta);
      subscribeTopic(`job:${r.job_id}`);
      renderStatus = 'queued';
      const id = r.job_id;
      pollTimer = setInterval(() => void refresh(id), 2500);
      void refresh(id);
    } catch (e) {
      rendering = false;
      renderStatus = errorText(e);
      renderError = true;
    }
  }

  async function cancel() {
    const id = jobId;
    if (!id) return;
    renderStatus = 'cancelling…';
    try {
      await api.jobs.cancel(id);
    } catch (e) {
      renderError = true;
      renderStatus = errorText(e);
      reconnectAvailable = true;
      return;
    }
    void refresh(id);
  }

  function reconnectRender() {
    if (!jobId) return;
    reconnectAvailable = false;
    renderError = false;
    renderStatus = `Reconnecting to ${activeRenderMeta?.title ?? 'render'}…`;
    subscribeTopic(`job:${jobId}`);
    clearInterval(pollTimer);
    const id = jobId;
    pollTimer = setInterval(() => void refresh(id), 2500);
    void refresh(id);
  }

  function selectHistoryItem(item: RenderHistoryItem) {
    lastResult = item;
    videoMissingMsg = '';
    jobId = item.jobId;
    job = null;
  }

  const tabs = [
    { id: 'part', label: 'Track' },
    { id: 'song', label: 'Song & render' },
    { id: 'video', label: 'Video preview' }
  ] as const;

  const shownVideoUrl = $derived(
    job && job.state === 'done' && job.result_url ? job.result_url : lastResult?.resultUrl ?? ''
  );
  const shownVideoJobId = $derived(
    job && job.state === 'done' && job.result_url ? job.id : lastResult?.jobId ?? null
  );
  const shownSummary = $derived.by(() => {
    if (job && job.state === 'done') {
      const bits: string[] = [];
      if (report) bits.push(`${report.duration.toFixed(1)} s`, `${report.size[0]}×${report.size[1]}`);
      if (job.size_bytes !== undefined) bits.push(`${(job.size_bytes / 1048576).toFixed(1)} MB`);
      return bits.join(' · ');
    }
    return lastResult?.meta.summary ?? '';
  });
  const shownProblems = $derived(report?.problems ?? lastResult?.meta.problems ?? []);
  const shownWarnings = $derived(job?.warnings ?? lastResult?.meta.warnings ?? []);

  onMount(async () => {
    volume = player.getVolume();
    muted = player.isMuted();
    void loadLibrary();
    const pendingRender = loadActiveRender();
    if (pendingRender) {
      activeRenderMeta = pendingRender;
      jobId = pendingRender.jobId;
      rendering = true;
      renderStatus = `Reconnecting to ${pendingRender.title}…`;
      subscribeTopic(`job:${pendingRender.jobId}`);
      pollTimer = setInterval(() => void refresh(pendingRender.jobId), 2500);
      void refresh(pendingRender.jobId);
    }
    await loadCorpora();
    const lastId = loadLastMidi();
    if (lastId && !song && !opening) {
      void open(lastId);
    }
  });

  onDestroy(() => {
    player.stop();
    clearInterval(pollTimer);
    for (const t of typingTimers.values()) clearTimeout(t);
    typingTimers.clear();
  });
</script>

<svelte:head><title>YTPMV · YTP Machine</title></svelte:head>
<svelte:window onkeydown={handleWindowKeyDown} />

<TopBar />

<div class="ytpmv">
  <div class="project-tabs" role="tablist" aria-label="YTPMV views">
    <button role="tab" type="button" aria-selected={view === 'editor'} disabled={!song} onclick={() => (view = 'editor')}>Editor</button>
    <button
      role="tab"
      type="button"
      aria-selected={view === 'library'}
      onclick={() => {
        popoverPartId = null;
        view = 'library';
      }}
    >MIDI library</button>
    <span class="spacer"></span>
    <div class="modes" role="group" aria-label="YTPMV interface">
      <button type="button" aria-pressed={mode === 'simple'} onclick={() => (mode = 'simple')}>Simple</button>
      <button type="button" aria-pressed={mode === 'advanced'} onclick={() => (mode = 'advanced')}>Advanced</button>
    </div>
  </div>

  {#if view === 'library'}
    <section class="view">
      <MidiImport status={uploadStatus} statusError={uploadError} busy={uploading} {onfile} />
      <MidiLibrary
        {entries}
        loading={libLoading}
        error={libError}
        {opening}
        currentMidiId={song?.midiId ?? null}
        onopen={open}
        onrename={rename}
        ondelete={remove}
      />
    </section>
  {:else if song}
    <section class="view">
      <SongBar {song} canRender={$can('export.render')} rendering={rendering || busyParts.size > 0} onimport={() => (view = 'library')} onrender={render} />
      <SoundDefaults
        bind:voice={$selectedVoice}
        bind:chip
        bind:synth={o.synth}
        chipsInfo={song.analysis.instruments.chips}
        onchipchange={() => recordChange('chip')}
      />
      {#if !$selectedVoice && !o.synth}
        <p class="note">No voice is installed, so there are no words to sing. Tick “chip only (no voice)” under Song &amp; render to hear this song on the chips.</p>
      {/if}
      <TransportBar
        bind:playhead
        duration={songDuration()}
        {playing}
        {paused}
        loading={busy === 'mix'}
        {buffering}
        {loop}
        {volume}
        {muted}
        {soloCount}
        bind:useRange
        bind:rangeStart
        bind:rangeLength
        {canUndo}
        {canRedo}
        active={view === 'editor'}
        {status}
        {statusError}
        onTogglePlay={togglePlay}
        onStop={stop}
        onScrub={handleScrub}
        onSkip={handleSkip}
        onRestart={handleRestart}
        onToggleLoop={handleToggleLoop}
        onVolumeChange={handleVolumeChange}
        onToggleMute={handleToggleMute}
        onundo={handleUndo}
        onredo={handleRedo}
        onrangechange={() => stop()}
      />

      <div class="card parts-card">
        <details class="track-tools" open>
          <summary>Find &amp; manage tracks</summary>
          <div id="parts-tools" class="parts-tools">
            <input
              id="part-search"
              type="search"
              bind:value={partSearch}
              placeholder="find a part, voice or sample…"
              aria-label="Filter parts"
            />
            <select id="part-filter" bind:value={partFilter} aria-label="Filter parts by role">
              <option value="all">all parts</option>
              <option value="lead">tune</option>
              <option value="bass">bass</option>
              <option value="drums">drums</option>
              <option value="muted">muted</option>
              <option value="solo">solo</option>
            </select>
            <span id="part-count" class="count">{filteredParts.length} / {song.parts.length} parts</span>
            <span id="save-state" class="save-state" role="status">{saveState}</span>
          </div>
          <div class="bulk-inline">
            {#if !o.synth}
              <select bind:value={bulkCorpus} aria-label="Corpus to apply to all voice parts">
                <option value="">Follow song default</option>
                {#each $corpora as c (c.name)}<option value={c.name}>{c.name}</option>{/each}
              </select>
              <button
                type="button"
                disabled={busyParts.size > 0}
                title="Includes voice parts hidden by the filter"
                onclick={() => void applyCorpusToAllVoiceParts(bulkCorpus)}
              >apply corpus to all voice parts</button>
            {/if}
            <button type="button" onclick={unmuteAll}>unmute all</button>
            <button type="button" onclick={clearSolo}>clear solo</button>
            <button type="button" onclick={resetParts} title="Restore each part's suggested settings; undo can restore your changes">reset to suggestions</button>
          </div>
        </details>

        {#if mode === 'advanced'}
          <Timeline
            {song}
            parts={filteredParts}
            defaultVoice={$selectedVoice}
            {chip}
            synth={o.synth}
            speed={Number(o.speed) || 1}
            {selected}
            bind:playhead
            {playing}
            bind:useRange
            bind:rangeStart
            bind:rangeLength
            {busyParts}
            empty={song.parts.length ? 'No tracks match this filter.' : 'This song has no parts.'}
            onselect={(id) => {
              selected = id;
              tab = 'part';
            }}
            onflag={flag}
            oncorpuschange={(id, corpus) => void changePartCorpus(id, corpus)}
            onopensound={(id, el) => {
              selected = id;
              popoverPartId = id;
              popoverAnchor = el;
            }}
            ontoggleplay={togglePlay}
            onseek={handleSeek}
            onclearrange={stop}
          />
          <div class="editor-tabs" role="tablist" aria-label="Workbench controls">
            {#each tabs as t (t.id)}
              <button role="tab" type="button" aria-selected={tab === t.id} onclick={() => (tab = t.id)}>{t.label}</button>
            {/each}
          </div>
          <div class="dock">
            {#if tab === 'part'}
              <TrackInspector
                part={part}
                analysis={song.analysis}
                defaultVoice={$selectedVoice}
                {chip}
                synth={o.synth}
                busy={busy === 'mix' ? '' : busy}
                sampleError={part ? (sampleErrors[part.id] ?? '') : ''}
                onplaypart={() => part && void playPart(part)}
                onplayword={() => part && playWord(part)}
                onvoice={() => part && void changePartCorpus(part.id, part.corpus)}
                onsamplechange={(p) => void refreshSample(p)}
                ontextinput={onTextInput}
                onedit={(k) => recordChange(k)}
              />
            {:else if tab === 'song'}
              <SongOptions
                bind:o
                analysis={song.analysis}
                onresetparts={resetParts}
                onapplycorpus={(c) => void applyCorpusToAllVoiceParts(c)}
                onunmuteall={unmuteAll}
                onclearsolo={clearSolo}
                onedit={(k) => recordChange(k)}
              />
            {:else}
              <VideoPreview
                parts={song.parts}
                analysis={song.analysis}
                defaultVoice={$selectedVoice}
                {chip}
                synth={o.synth}
                bind:layout
                bind:fit
                bind:center
                bind:tileOrder={song.tile_order}
                onselect={(id) => {
                  selected = id;
                  tab = 'part';
                }}
                onedit={(k) => recordChange(k, false)}
              />
            {/if}
          </div>
          <div class="footer"><span>{song.description}</span></div>
        {:else}
          <SimpleView
            parts={filteredParts}
            analysis={song.analysis}
            defaultVoice={$selectedVoice}
            {chip}
            synth={o.synth}
            busy={busy === 'mix' ? '' : busy}
            {sampleErrors}
            onplaypart={(p) => void playPart(p)}
            onplayword={playWord}
            onvoice={(p) => void changePartCorpus(p.id, p.corpus)}
            onsamplechange={(p) => void refreshSample(p)}
            ontextinput={onTextInput}
            onedit={(k) => recordChange(k)}
          />
          <SongOptions
            bind:o
            analysis={song.analysis}
            onresetparts={resetParts}
            onapplycorpus={(c) => void applyCorpusToAllVoiceParts(c)}
            onunmuteall={unmuteAll}
            onclearsolo={clearSolo}
            onedit={(k) => recordChange(k)}
          />
          <VideoPreview
            parts={song.parts}
            analysis={song.analysis}
            defaultVoice={$selectedVoice}
            {chip}
            synth={o.synth}
            bind:layout
            bind:fit
            bind:center
            bind:tileOrder={song.tile_order}
            onedit={(k) => recordChange(k, false)}
          />
        {/if}
      </div>

      {#if rendering || renderStatus || reconnectAvailable}
        <div class="card render">
          <div class="line">
            <span class:err={renderError} role="status">{renderStatus}</span>
            {#if reconnectAvailable && jobId}
              <button type="button" onclick={reconnectRender}>Reconnect</button>
            {/if}
            {#if rendering && jobId}<button type="button" onclick={cancel}>Cancel</button>{/if}
          </div>
          {#if progress !== null}
            <div class="track"><div class="bar" class:indeterminate={progress < 0} style:width={progress >= 0 ? `${Math.round(progress * 100)}%` : undefined}></div></div>
          {/if}
        </div>
      {/if}

      {#if resultState.text || shownVideoUrl || renderHistory.length}
        <div class="card result">
          {#if resultState.text}
            <div id="result-state" class="result-state" class:stale={resultState.stale} role="status">
              {videoMissingMsg || resultState.text}
            </div>
          {/if}
          {#if shownVideoUrl}
            {#key shownVideoUrl}
              <video
                src={shownVideoUrl}
                controls
                playsinline
                preload="metadata"
                onerror={() => {
                  videoMissingMsg = 'This saved video is no longer available on the server. Render it again to create a new export.';
                }}
              ><track kind="captions" /></video>
              <div class="line">
                <span>{shownSummary}</span>
                {#if shownVideoJobId}
                  <button type="button" class="btn" title="Re-encode this video with another preset" onclick={() => { jobId = shownVideoJobId; exporting = true; }}>⇥ export…</button>
                {/if}
                <a class="btn" href={shownVideoUrl} download="{song.title || 'ytpmv'}.mp4">download</a>
                {#if $can('studio.use') && $can('project.write')}
                  <button type="button" class="btn" disabled={openingStudio} onclick={openInStudio}>{openingStudio ? 'Opening…' : 'Open in Studio'}</button>
                {/if}
              </div>
              {#each shownProblems as p, i (i)}<p class="warn">{p}</p>{/each}
              {#each shownWarnings as w, i (i)}<p class="warn">{w}</p>{/each}
            {/key}
          {/if}
          {#if renderHistory.length}
            <details id="recent-renders" class="recent-renders">
              <summary>recent renders on this device ({renderHistory.length})</summary>
              <div class="render-history">
                {#each renderHistory as item (item.resultUrl)}
                  <button
                    type="button"
                    class:on={lastResult?.resultUrl === item.resultUrl}
                    onclick={() => selectHistoryItem(item)}
                  >{item.meta.title} · {new Date(item.meta.at).toLocaleString()}</button>
                {/each}
              </div>
            </details>
          {/if}
        </div>
      {/if}

      {#if exporting && jobId}
        <ExportDialog job_id={jobId} onclose={() => (exporting = false)} />
      {/if}

      <InstrumentPopover
        open={Boolean(popoverPartId && popoverPart)}
        {song}
        part={popoverPart}
        anchor={popoverAnchor}
        defaultVoice={$selectedVoice}
        {chip}
        synth={o.synth}
        {renderOptions}
        busy={busy === 'mix' ? '' : busy}
        onclose={() => (popoverPartId = null)}
        onvoice={(p) => void changePartCorpus(p.id, p.corpus)}
        onsamplechange={(p) => void refreshSample(p)}
        ontextinput={onTextInput}
        onedit={(k) => recordChange(k)}
        onplaypattern={(p) => playPart(p)}
        onstopforbank={stop}
        onstopaudition={stop}
      />
    </section>
  {/if}
</div>

<style>
  .ytpmv { width: min(1440px, 100% - 2rem); margin: 0 auto 3rem; }
  .project-tabs { display: flex; gap: 1rem; margin: 1rem 0 0; padding: 0 1rem; border-bottom: 1px solid var(--line); align-items: center; }
  .project-tabs > button {
    padding: .7rem .2rem; border: 0; border-radius: 0; background: transparent; color: var(--muted); font-size: .82rem;
  }
  .project-tabs > button:hover:not(:disabled) { background: transparent; color: var(--text); }
  .project-tabs > button[aria-selected='true'] { color: var(--text); box-shadow: inset 0 -2px var(--yellow); }
  .spacer { flex: 1; }
  .modes { display: flex; gap: 0; }
  .modes button { font-size: .72rem; min-height: 30px; border-radius: 0; }
  .modes button[aria-pressed='true'] { background: var(--yellow); color: #000; border-color: var(--yellow); }
  .view { display: flex; flex-direction: column; }
  .view > :global(.card:first-child) { margin-top: 1.25rem; }
  .note { margin: 0; padding: .5rem 1rem; font-size: .74rem; color: var(--amber); background: var(--surface); }
  .parts-card { border-radius: 0; padding: 0; background: var(--surface); margin: 0; }
  .track-tools { border-bottom: 1px solid var(--line); padding: .35rem 1rem .55rem; }
  .track-tools summary { font-size: .72rem; color: var(--muted); cursor: pointer; padding: .2rem 0; }
  .parts-tools { display: flex; align-items: center; flex-wrap: wrap; gap: .5rem; margin: .45rem 0; }
  .parts-tools input[type='search'] { flex: 1; min-width: 10rem; min-height: 32px; font-size: .72rem; }
  .parts-tools select { min-height: 32px; font-size: .72rem; }
  .parts-tools .count, .parts-tools .save-state { font-size: .7rem; color: var(--muted); }
  .bulk-inline { display: flex; flex-wrap: wrap; gap: .45rem; align-items: center; }
  .bulk-inline select, .bulk-inline button { font-size: .7rem; min-height: 30px; }
  .editor-tabs { display: flex; gap: 1rem; padding: .4rem .8rem 0; border-bottom: 1px solid var(--line-2); }
  .editor-tabs button { font-size: .75rem; border: 0; background: transparent; border-radius: 0; padding: .55rem .2rem; color: var(--muted); }
  .editor-tabs button:hover:not(:disabled) { background: transparent; color: var(--text); }
  .editor-tabs button[aria-selected='true'] { color: var(--text); box-shadow: inset 0 -2px var(--yellow); }
  .dock { min-height: 230px; }
  .footer { display: flex; padding: .55rem 1rem; border-top: 1px solid var(--line); font-size: .65rem; color: var(--muted); }
  .render, .result { border-radius: 0; margin: 0; padding: .8rem 1rem; background: var(--surface); }
  .line { display: flex; align-items: center; gap: .8rem; font-size: .76rem; color: var(--muted); flex-wrap: wrap; }
  .line span { flex: 1; }
  .track { height: 3px; background: var(--line); border-radius: 999px; overflow: hidden; margin-top: .6rem; }
  .bar { height: 100%; width: 0; background: var(--yellow); transition: width .35s var(--ease); }
  .bar.indeterminate { width: 30%; }
  .result-state { font-size: .75rem; color: var(--muted); margin-bottom: .55rem; }
  .result-state.stale { color: var(--amber); }
  .result video { width: 100%; max-height: 70vh; background: #000; margin-bottom: .6rem; aspect-ratio: 16 / 9; object-fit: contain; }
  .warn { margin: .3rem 0 0; font-size: .72rem; color: var(--amber); }
  .recent-renders { margin-top: .75rem; padding-top: .55rem; border-top: 1px solid var(--line); font-size: .74rem; color: var(--muted); }
  .recent-renders summary { cursor: pointer; }
  .render-history { display: flex; flex-wrap: wrap; gap: .4rem; margin-top: .45rem; }
  .render-history button { font-size: .72rem; white-space: normal; }
  .render-history button.on { border-color: var(--yellow); color: var(--yellow); }
  @media (max-width: 650px) {
    .ytpmv { width: 100%; }
    .dock { min-height: 0; }
    .parts-tools input[type='search'] { min-width: 0; width: 100%; flex-basis: 100%; }
  }
</style>
