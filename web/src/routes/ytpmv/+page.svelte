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
    suggest,
    UndoHistory,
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
  import RenderQueuePanel, { type RenderQueueJob } from '#lib/components/ytpmv/RenderQueuePanel.svelte';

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

  // Render queue state
  const QUEUE_KEY = 'ytpmv-render-queue';
  const MAX_QUEUE_ITEMS = 40;
  let queueJobs = $state<RenderQueueJob[]>([]);
  let queuingRender = $state(false);
  let queueError = $state('');
  let expandedJobId = $state<string | null>(null);
  let highlightedJobId = $state<string | null>(null);
  let exportJobId = $state<string | null>(null);
  const checkedUnknownJobIds = new Set<string>();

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

  const currentPlaySig = $derived.by(() => {
    if (!song) return '';
    return arrangementSignature(
      { ...renderOptions(), midiId: song.midiId },
      serverParts(song, { chip, synth: o.synth, defaultVoice: $selectedVoice, applySolo: true })
    );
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
    const anySolo = s.parts.some((p) => p.solo);
    if (!s.parts.some((p) => !p.mute && (!anySolo || p.solo))) {
      status = 'Every track is muted — unmute a track to hear the preview.';
      statusError = true;
      return;
    }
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

  // ── Render queue ───────────────────────────────────────────────────────────

  const isActiveState = (s: JobState) => s === 'queued' || s === 'running';

  function buildSummary(j: JobRecord): string {
    const rep = j.kind === 'ytpmv' ? (j.report as unknown as YtpmvReport | undefined) : undefined;
    const bits: string[] = [];
    if (rep) bits.push(`${rep.duration.toFixed(1)} s`, `${rep.size[0]}×${rep.size[1]}`);
    if (j.size_bytes !== undefined) bits.push(`${(j.size_bytes / 1048576).toFixed(1)} MB`);
    return bits.join(' · ');
  }

  function compactJobForStorage(j: RenderQueueJob): RenderQueueJob {
    const { timeline: _tl, options, ...rest } = j;
    const safeOptions: Record<string, unknown> = {};
    if (options && typeof options.midi_id === 'string') safeOptions.midi_id = options.midi_id;
    if (options && options.options && typeof options.options === 'object') safeOptions.options = options.options;
    return { ...rest, options: safeOptions };
  }

  function persistQueue(list: RenderQueueJob[]): void {
    const trimmed = list.slice(0, MAX_QUEUE_ITEMS);
    storage.set(QUEUE_KEY, trimmed.map(compactJobForStorage));

    const historyItems: RenderHistoryItem[] = trimmed
      .filter((j) => j.state === 'done' && !j.missing && j.midiId)
      .slice(0, 5)
      .map((j) => {
        const rep = j.kind === 'ytpmv' ? (j.report as unknown as YtpmvReport | undefined) : undefined;
        return {
          jobId: j.id,
          resultUrl: j.result_url ?? api.jobs.resultUrl(j.id),
          meta: {
            midiId: j.midiId ?? '',
            title: j.title || j.text || 'ytpmv',
            signature: j.signature ?? '',
            at: Date.parse(j.finished_at || j.created_at) || Date.now(),
            summary: j.summary || buildSummary(j),
            options: (j.options?.options as Record<string, unknown> | undefined) ?? {},
            warnings: j.warnings ?? [],
            problems: rep?.problems ?? [],
            report: rep
          }
        };
      });
    saveRenderHistory(historyItems);

    const active = trimmed.find((j) => isActiveState(j.state));
    if (active) {
      saveActiveRender({
        jobId: active.id,
        midiId: active.midiId ?? '',
        title: active.title || active.text || 'ytpmv',
        signature: active.signature ?? '',
        at: Date.parse(active.created_at) || Date.now(),
        options: (active.options?.options as Record<string, unknown> | undefined) ?? {}
      });
    } else {
      saveActiveRender(null);
    }
  }

  function loadInitialQueue(): RenderQueueJob[] {
    const saved = storage.get<unknown>(QUEUE_KEY, []);
    const map = new Map<string, RenderQueueJob>();
    if (Array.isArray(saved)) {
      for (const raw of saved) {
        const j = raw as Partial<RenderQueueJob> | null;
        if (!j || typeof j.id !== 'string' || typeof j.state !== 'string') continue;
        map.set(j.id, {
          owner: 0,
          owner_name: '',
          progress: 0,
          created_at: new Date().toISOString(),
          text: j.title ?? j.id,
          voice: '',
          captions: false,
          options: {},
          warnings: [],
          ...j,
          kind: j.kind ?? 'ytpmv'
        } as RenderQueueJob);
      }
    }

    const pending = loadActiveRender();
    if (pending && !map.has(pending.jobId)) {
      map.set(pending.jobId, {
        id: pending.jobId,
        owner: 0,
        owner_name: '',
        kind: 'ytpmv',
        state: 'queued',
        progress: 0,
        message: 'reconnecting…',
        created_at: new Date(pending.at || Date.now()).toISOString(),
        text: pending.title,
        title: pending.title,
        voice: '',
        captions: false,
        options: { midi_id: pending.midiId, options: pending.options },
        warnings: [],
        midiId: pending.midiId,
        signature: pending.signature
      });
    }

    for (const h of loadRenderHistory()) {
      if (map.has(h.jobId)) continue;
      map.set(h.jobId, {
        id: h.jobId,
        owner: 0,
        owner_name: '',
        kind: 'ytpmv',
        state: 'done',
        progress: 1,
        created_at: new Date(h.meta.at || Date.now()).toISOString(),
        finished_at: new Date(h.meta.at || Date.now()).toISOString(),
        text: h.meta.title,
        title: h.meta.title,
        voice: '',
        captions: false,
        options: { midi_id: h.meta.midiId, options: h.meta.options },
        report: h.meta.report as unknown as JobRecord['report'],
        warnings: h.meta.warnings ?? [],
        result_url: h.resultUrl,
        midiId: h.meta.midiId,
        signature: h.meta.signature,
        summary: h.meta.summary
      });
    }

    return [...map.values()];
  }

  function upsertQueueJob(next: RenderQueueJob): void {
    const idx = queueJobs.findIndex((x) => x.id === next.id);
    if (idx >= 0) {
      const prev = queueJobs[idx];
      const merged: RenderQueueJob = {
        ...prev,
        ...next,
        title: next.title || prev.title || next.text,
        midiId: next.midiId || prev.midiId,
        signature: next.signature || prev.signature,
        summary: next.summary || prev.summary
      };
      queueJobs = queueJobs.map((x, i) => (i === idx ? merged : x));
    } else {
      queueJobs = [next, ...queueJobs].slice(0, MAX_QUEUE_ITEMS);
    }
    persistQueue(queueJobs);
  }

  function removeQueueJob(id: string): void {
    queueJobs = queueJobs.filter((x) => x.id !== id);
    if (expandedJobId === id) expandedJobId = null;
    if (highlightedJobId === id) highlightedJobId = null;
    persistQueue(queueJobs);
  }

  async function refreshJob(id: string): Promise<void> {
    const prev = queueJobs.find((x) => x.id === id);
    const prevState = prev?.state;
    try {
      const j = await api.jobs.get(id);
      if (j.kind && j.kind !== 'ytpmv') {
        if (prev) removeQueueJob(id);
        return;
      }
      const midiFromOpts = typeof j.options?.midi_id === 'string' ? j.options.midi_id : undefined;
      const merged: RenderQueueJob = {
        ...prev,
        ...j,
        title: j.text || prev?.title,
        midiId: prev?.midiId || midiFromOpts,
        summary: buildSummary(j) || prev?.summary,
        missing: false
      };
      upsertQueueJob(merged);

      if (prevState && isActiveState(prevState) && merged.state === 'done') {
        highlightedJobId = merged.id;
        expandedJobId = merged.id;
      }
    } catch (e) {
      if (!prev) return;
      if (e instanceof ApiError && e.status === 404) {
        if (isActiveState(prev.state)) {
          upsertQueueJob({
            ...prev,
            state: 'failed',
            error: 'Server no longer remembers this render.'
          });
        } else if (prev.state === 'done') {
          upsertQueueJob({ ...prev, missing: true });
        }
      }
    }
  }

  async function refreshAllJobs(): Promise<void> {
    const ids = queueJobs.map((j) => j.id);
    await Promise.allSettled(ids.map((id) => refreshJob(id)));
  }

  async function refreshActiveJobs(): Promise<void> {
    const activeIds = queueJobs.filter((j) => isActiveState(j.state)).map((j) => j.id);
    if (!activeIds.length) return;
    await Promise.allSettled(activeIds.map((id) => refreshJob(id)));
  }

  const hasActiveJobs = $derived(queueJobs.some((j) => isActiveState(j.state)));

  $effect(() => {
    if (!hasActiveJobs) return;
    const timer = setInterval(() => void refreshActiveJobs(), 1500);
    return () => clearInterval(timer);
  });

  $effect(() => {
    const events = $jobEvents;
    untrack(() => {
      for (const ev of Object.values(events)) {
        const existing = queueJobs.find((j) => j.id === ev.id);
        if (existing) {
          if (!isActiveState(existing.state) && isActiveState(ev.state)) continue;
          if (!isActiveState(ev.state) && isActiveState(existing.state)) {
            void refreshJob(ev.id);
            continue;
          }
          if (existing.state !== ev.state || existing.progress !== ev.progress || existing.message !== ev.message) {
            upsertQueueJob({
              ...existing,
              state: ev.state,
              progress: ev.progress,
              message: ev.message ?? existing.message
            });
          }
        } else if (!checkedUnknownJobIds.has(ev.id)) {
          checkedUnknownJobIds.add(ev.id);
          void api.jobs
            .get(ev.id)
            .then((j) => {
              if (j.kind !== 'ytpmv') return;
              subscribeTopic(`job:${j.id}`);
              const midiFromOpts = typeof j.options?.midi_id === 'string' ? j.options.midi_id : undefined;
              upsertQueueJob({
                ...j,
                title: j.text,
                midiId: midiFromOpts,
                summary: buildSummary(j)
              });
            })
            .catch(() => {
              /* ignore unreachable/forbidden job */
            });
        }
      }
    });
  });

  async function openInStudio(targetJob: RenderQueueJob) {
    try {
      let fullJob: JobRecord = targetJob;
      if (!targetJob.options?.parts) {
        try {
          fullJob = await api.jobs.get(targetJob.id);
        } catch {
          /* fall back to stored/current parts */
        }
      }
      const r = await api.ytpmv.plan({
        midi_id: fullJob.options?.midi_id ?? targetJob.midiId ?? song?.midiId,
        parts:
          fullJob.options?.parts ??
          (song ? serverParts(song, { chip, synth: o.synth, defaultVoice: $selectedVoice, applySolo: false }) : []),
        options: fullJob.options?.options ?? renderOptions(),
        voice: fullJob.voice || $selectedVoice || undefined,
        name: targetJob.title || fullJob.text || song?.title || undefined,
        save: true
      });
      await goto(`/studio?project=${r.id}`);
    } catch (e) {
      queueError = errorText(e);
    }
  }

  async function render() {
    if (!song || busyParts.size > 0 || queuingRender) return;
    queuingRender = true;
    queueError = '';
    const s = song;
    const opts = renderOptions();
    const partsPayload = serverParts(s, { chip, synth: o.synth, defaultVoice: $selectedVoice, applySolo: false });
    const sig = arrangementSignature({ ...opts, midiId: s.midiId }, partsPayload);
    const voice = o.synth ? undefined : $selectedVoice || undefined;
    try {
      const r = await api.ytpmv.render({
        midi_id: s.midiId,
        parts: partsPayload,
        options: opts,
        voice
      });
      const nowIso = new Date().toISOString();
      const newJob: RenderQueueJob = {
        id: r.job_id,
        owner: 0,
        owner_name: '',
        kind: 'ytpmv',
        state: 'queued',
        progress: 0,
        message: 'queued',
        created_at: nowIso,
        text: s.title || 'untitled',
        title: s.title || 'untitled',
        voice: voice ?? '',
        captions: false,
        options: { midi_id: s.midiId, options: opts },
        warnings: [],
        midiId: s.midiId,
        signature: sig
      };
      upsertQueueJob(newJob);
      highlightedJobId = r.job_id;
      subscribeTopic(`job:${r.job_id}`);
      void refreshJob(r.job_id);
    } catch (e) {
      queueError = errorText(e);
    } finally {
      queuingRender = false;
    }
  }

  async function cancelJob(id: string) {
    queueError = '';
    try {
      await api.jobs.cancel(id);
      void refreshJob(id);
    } catch (e) {
      queueError = errorText(e);
    }
  }

  async function deleteJob(id: string) {
    queueError = '';
    try {
      await api.jobs.cancel(id);
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 404)) {
        queueError = errorText(e);
        return;
      }
    }
    removeQueueJob(id);
  }

  const tabs = [
    { id: 'part', label: 'Track' },
    { id: 'song', label: 'Song & render' },
    { id: 'video', label: 'Video preview' }
  ] as const;

  onMount(async () => {
    volume = player.getVolume();
    muted = player.isMuted();
    void loadLibrary();

    subscribeTopic('jobs');
    queueJobs = loadInitialQueue();
    for (const qj of queueJobs) {
      if (isActiveState(qj.state)) subscribeTopic(`job:${qj.id}`);
    }
    if (queueJobs.length) void refreshAllJobs();

    await loadCorpora();
    const lastId = loadLastMidi();
    if (lastId && !song && !opening) {
      void open(lastId);
    }
  });

  onDestroy(() => {
    player.stop();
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

  <div class="ytpmv-layout">
    <div class="ytpmv-main">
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
      <SongBar {song} canRender={$can('export.render')} rendering={queuingRender || busyParts.size > 0} onimport={() => (view = 'library')} onrender={render} />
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

    <div class="ytpmv-queue-col">
      {#if queueError}
        <div class="queue-err" role="alert">
          <span>{queueError}</span>
          <button type="button" onclick={() => (queueError = '')} aria-label="Dismiss error">×</button>
        </div>
      {/if}
      <RenderQueuePanel
        jobs={queueJobs}
        bind:expandedJobId
        {highlightedJobId}
        currentMidiId={song?.midiId ?? null}
        canRender={$can('export.render') && Boolean(song)}
        rendering={queuingRender || busyParts.size > 0}
        onrender={render}
        oncancel={(id) => void cancelJob(id)}
        onrefresh={() => void refreshAllJobs()}
        ondelete={(id) => void deleteJob(id)}
        onexport={(id) => (exportJobId = id)}
        onstudio={$can('studio.use') && $can('project.write') ? (j) => void openInStudio(j) : undefined}
      />
    </div>
  </div>

  {#if exportJobId}
    <ExportDialog job_id={exportJobId} onclose={() => (exportJobId = null)} />
  {/if}
</div>

<style>
  .ytpmv { width: min(1560px, 100% - 2rem); margin: 0 auto 3rem; }
  .ytpmv-layout { display: grid; grid-template-columns: minmax(0, 1fr) 350px; gap: 1rem; align-items: start; }
  .ytpmv-main { min-width: 0; }
  .ytpmv-queue-col { position: sticky; top: 1rem; margin-top: 1.25rem; display: flex; flex-direction: column; gap: .5rem; }
  .queue-err {
    display: flex; align-items: center; justify-content: space-between; gap: .5rem;
    padding: .45rem .65rem; border-radius: 6px; font-size: .72rem;
    background: #241212; border: 1px solid #5a1f1f; color: var(--red);
  }
  .queue-err button { min-height: 22px; padding: .05rem .35rem; font-size: .72rem; background: transparent; border: 0; color: var(--red); }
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
  @media (max-width: 1160px) {
    .ytpmv-layout { grid-template-columns: minmax(0, 1fr); }
    .ytpmv-queue-col { position: static; margin-top: 1rem; }
  }
  @media (max-width: 650px) {
    .ytpmv { width: 100%; }
    .dock { min-height: 0; }
    .parts-tools input[type='search'] { min-width: 0; width: 100%; flex-basis: 100%; }
  }
</style>
