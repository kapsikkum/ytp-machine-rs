<script lang="ts">
  import { onDestroy, onMount, tick } from 'svelte';
  import {
    api,
    errorText,
    type ClipRating,
    type RichCorpusClip,
    type RichCorpusDiagnostics,
    type SourceAlignStatus
  } from '#lib/api.ts';
  import { can } from '#lib/auth.ts';
  import { corpora, loadCorpora, selectedVoice } from '#lib/voice.ts';
  import type { CorpusSource } from '#lib/types.ts';
  import TopBar from '#lib/components/TopBar.svelte';
  import CorpusPack from '#lib/components/editor/CorpusPack.svelte';
  import WaveformCanvas from '#lib/components/editor/WaveformCanvas.svelte';

  const _LEAD = 30;

  let gain = $state(1);
  let zoom = $state(1.5);
  let spectrogram = $state(false);

  let sources = $state<CorpusSource[]>([]);
  let sourcesLoading = $state(false);
  let sourceId = $state<number | null>(null);

  let clips = $state<RichCorpusClip[]>([]);
  let clipsLoading = $state(false);
  let search = $state('');

  let selected = $state<RichCorpusClip | null>(null);
  let wWord = $state('');
  let wStart = $state<string | number>('');
  let wEnd = $state<string | number>('');

  let rWord = $state('');
  let rScore = $state(-1);

  let aWord = $state('');
  let aStart = $state<string | number>('');
  let aEnd = $state<string | number>('');

  let playhead = $state(0);
  let followTime = $state<number | null>(null);
  let waveView = $state<{ start: number; end: number }>({ start: 0, end: 3 });
  let videoEl = $state<HTMLVideoElement>();

  let busy = $state(false);
  let status = $state('');
  let statusKind = $state<'ok' | 'err' | ''>('');

  let showDiagnostics = $state(false);
  let diagLoading = $state(false);
  let diagError = $state('');
  let diagnostics = $state<RichCorpusDiagnostics | null>(null);

  let alignStatus = $state<SourceAlignStatus | null>(null);
  let alignBusy = $state(false);
  let alignTimer: number | null = null;
  let alignReq = 0;

  // Wall-clock playback state
  let playUntil: number | null = null;
  let stopTimer: number | null = null;
  let pendingSeekHandler: (() => void) | null = null;
  let pendingArmHandler: (() => void) | null = null;
  let watching = false;
  let rafId = 0;

  // Deep-link ?clip=N&word=W handled once on initial corpus load
  let deepLinkPending = true;
  let wordRefs: Record<string, HTMLButtonElement | undefined> = {};

  const current = $derived($corpora.find((c) => c.name === $selectedVoice) ?? $corpora[0]);
  const corpusName = $derived(current?.name ?? '');
  const counts = $derived(
    current
      ? `${current.clips.toLocaleString()} clips · ${current.words.toLocaleString()} words · ${current.sources.toLocaleString()} videos`
      : ''
  );
  const mediaSrc = $derived(
    corpusName && sourceId !== null
      ? `${api.corpora.mediaUrl(corpusName, sourceId)}?c=${encodeURIComponent(corpusName)}`
      : undefined
  );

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

  function fmt(t: number): string {
    return t.toFixed(3);
  }

  const selStartNum = $derived(parseTime(wStart));
  const selEndNum = $derived(parseTime(wEnd));
  const addStartNum = $derived(parseTime(aStart));
  const addEndNum = $derived(parseTime(aEnd));

  const isDirty = $derived(
    !!selected &&
      (wWord !== selected.word ||
        String(wStart) !== fmt(selected.start_time) ||
        String(wEnd) !== fmt(selected.end_time))
  );

  const selectedNeighbours = $derived.by(() => {
    if (!selected) return { prev: null as RichCorpusClip | null, next: null as RichCorpusClip | null };
    const i = clips.findIndex((c) => c.id === selected!.id && c.kind === selected!.kind);
    return {
      prev: i > 0 ? clips[i - 1] : null,
      next: i >= 0 && i < clips.length - 1 ? clips[i + 1] : null
    };
  });

  function normalizeRatings(raw: ClipRating[] | Record<string, number> | undefined): ClipRating[] {
    if (!raw) return [];
    if (Array.isArray(raw)) {
      return [...raw].sort((a, b) => a.word.localeCompare(b.word));
    }
    return Object.entries(raw)
      .map(([word, score]) => ({ word, score }))
      .sort((a, b) => a.word.localeCompare(b.word));
  }

  const selectedRatings = $derived(normalizeRatings(selected?.ratings));

  function clipFlags(c: RichCorpusClip): string[] {
    return Array.isArray(c.flags) ? c.flags : [];
  }

  function setStatus(msg: string, kind: 'ok' | 'err' | '' = '') {
    status = msg;
    statusKind = kind;
  }

  function mayLeave(): boolean {
    return !isDirty || confirm(`Unsaved changes to “${selected?.word ?? ''}”. Discard them?`);
  }

  function clearAlignPoll() {
    if (alignTimer !== null) {
      window.clearTimeout(alignTimer);
      alignTimer = null;
    }
  }

  function cancelPlayback() {
    followTime = null;
    if (stopTimer !== null) {
      window.clearTimeout(stopTimer);
      stopTimer = null;
    }
    playUntil = null;
    if (videoEl) {
      if (pendingSeekHandler) {
        videoEl.removeEventListener('seeked', pendingSeekHandler);
        pendingSeekHandler = null;
      }
      if (pendingArmHandler) {
        videoEl.removeEventListener('playing', pendingArmHandler);
        pendingArmHandler = null;
      }
      if (!videoEl.paused) videoEl.pause();
    }
  }

  function clearSelectionState() {
    selected = null;
    wWord = '';
    wStart = '';
    wEnd = '';
    rWord = '';
    rScore = -1;
  }

  function deselect() {
    if (!mayLeave()) return;
    cancelPlayback();
    clearSelectionState();
  }

  function resetCorpusState() {
    cancelPlayback();
    clearAlignPoll();
    alignStatus = null;
    sources = [];
    sourceId = null;
    clips = [];
    search = '';
    clearSelectionState();
    aWord = '';
    aStart = '';
    aEnd = '';
    playhead = 0;
    showDiagnostics = false;
    diagnostics = null;
    diagError = '';
    setStatus('');
  }

  let sourcesReq = 0;
  let clipsReq = 0;
  let diagReq = 0;

  async function refreshAlign() {
    clearAlignPoll();
    if (!corpusName || sourceId === null) {
      alignStatus = null;
      return;
    }
    const req = ++alignReq;
    const name = corpusName;
    const sid = sourceId;
    try {
      const st = await api.corpora.sourceAlignStatus(name, sid);
      if (req !== alignReq || name !== corpusName || sid !== sourceId) return;
      const wasRunning = alignStatus?.running ?? false;
      alignStatus = st;
      if (st.running) {
        alignTimer = window.setTimeout(() => void refreshAlign(), 1500);
        return;
      }
      if (st.result) {
        const r = st.result;
        setStatus(
          `aligned ${r.aligned}` +
            (r.no_pronunciation ? `, ${r.no_pronunciation} with no pronunciation` : '') +
            (r.failed ? `, ${r.failed} could not be measured` : ''),
          'ok'
        );
        if (wasRunning) {
          void loadClipsForSource(name, sid, selected ? { id: selected.id, kind: selected.kind } : undefined);
        }
      }
      if (st.error) {
        setStatus(`alignment failed: ${st.error}`, 'err');
      }
    } catch {
      if (req === alignReq && name === corpusName && sid === sourceId) {
        alignStatus = null;
      }
    }
  }

  async function triggerAlign() {
    if (!corpusName || sourceId === null || alignBusy || !$can('corpus.edit')) return;
    alignBusy = true;
    try {
      await api.corpora.sourceAlignTrigger(corpusName, sourceId);
      setStatus('measuring phonemes…');
      await refreshAlign();
    } catch (e) {
      setStatus(errorText(e), 'err');
      await refreshAlign();
    } finally {
      alignBusy = false;
    }
  }

  const alignButtonInfo = $derived.by(() => {
    const st = alignStatus;
    if (!st) return null;
    if (st.running) {
      const progress = st.total ? ` (${st.done ?? 0}/${st.total})` : '';
      return {
        label: `measuring phonemes…${progress}`,
        title: 'Measuring phoneme timings for this video…',
        disabled: true,
        busy: true
      };
    }
    if (!st.available) {
      return {
        label: 'cannot align here',
        title: st.reason || 'Forced alignment is unavailable on this server',
        disabled: true,
        busy: false
      };
    }
    if (st.pending > 0) {
      return {
        label: `align ${st.pending} clip${st.pending === 1 ? '' : 's'}`,
        title: 'Measure where each phoneme falls, for every clip of this video that has no times yet.',
        disabled: alignBusy || !$can('corpus.edit'),
        busy: false
      };
    }
    if (st.no_pronunciation > 0) {
      return {
        label: `${st.no_pronunciation} clip${st.no_pronunciation === 1 ? '' : 's'} need a pronunciation`,
        title:
          st.unknown_words && st.unknown_words.length
            ? `The dictionary has never heard of ${st.unknown_words.join(', ')}. Add them in the splice editor and this can place their sounds.`
            : 'Some clips need a pronunciation before they can be aligned.',
        disabled: true,
        busy: false
      };
    }
    return {
      label: 'all clips aligned',
      title: 'Every clip of this video has measured phoneme times.',
      disabled: true,
      busy: false
    };
  });

  async function loadSourcesForCorpus(name: string) {
    const req = ++sourcesReq;
    sourcesLoading = true;
    try {
      const list = await api.corpora.sources(name);
      if (req !== sourcesReq || name !== corpusName) return;
      sources = list;

      if (deepLinkPending && typeof window !== 'undefined') {
        deepLinkPending = false;
        const params = new URLSearchParams(window.location.search);
        const want = Number.parseInt(params.get('clip') ?? '', 10);
        if (Number.isFinite(want) && want > 0) {
          try {
            const at = await api.corpora.locateClip(name, want);
            if (req !== sourcesReq || name !== corpusName) return;
            const expected = (params.get('word') ?? '').toLowerCase();
            if (expected && at.word.toLowerCase() !== expected) {
              setStatus(
                `clip ${want} here is “${at.word}”, not “${expected}” — this link came from a different corpus`,
                'err'
              );
            }
            sourceId = at.source_id;
            await loadClipsForSource(name, at.source_id, { id: at.id, kind: at.kind }, true);
            return;
          } catch (e) {
            if (req !== sourcesReq || name !== corpusName) return;
            setStatus(`clip ${want}: ${errorText(e)}`, 'err');
          }
        }
      }

      const firstId = list[0]?.id ?? null;
      sourceId = firstId;
      if (firstId !== null) {
        await loadClipsForSource(name, firstId);
      } else {
        clips = [];
        alignStatus = null;
      }
    } catch (e) {
      if (req !== sourcesReq) return;
      setStatus(errorText(e), 'err');
    } finally {
      if (req === sourcesReq) sourcesLoading = false;
    }
  }

  async function loadClipsForSource(
    name: string,
    sid: number,
    focusClip?: { id: number; kind: 'word' | 'noise' },
    scrollToFocus = false
  ) {
    const req = ++clipsReq;
    clipsLoading = true;
    try {
      const list = await api.corpora.clips(name, { source_id: sid, kind: 'all', limit: 2000 });
      if (req !== clipsReq || name !== corpusName || sid !== sourceId) return;
      clips = list;
      void refreshAlign();
      if (focusClip) {
        const want = list.find((c) => c.id === focusClip.id && c.kind === focusClip.kind);
        if (want) {
          applySelectedClip(want);
          if (scrollToFocus) {
            await tick();
            const el = wordRefs[`${want.kind}:${want.id}`];
            el?.scrollIntoView({ block: 'center' });
          }
        }
      }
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
    if (activeCorpus && isDirty && !mayLeave()) {
      selectedVoice.set(activeCorpus);
      return;
    }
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
    if (!mayLeave()) {
      e.currentTarget.value = sourceId === null ? '' : String(sourceId);
      return;
    }
    cancelPlayback();
    clearAlignPoll();
    alignStatus = null;
    sourceId = nextId;
    clearSelectionState();
    aStart = '';
    aEnd = '';
    playhead = 0;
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
      videoEl.currentTime = t;
    } else {
      const onMeta = () => {
        if (videoEl) videoEl.currentTime = t;
      };
      videoEl.addEventListener('loadedmetadata', onMeta, { once: true });
    }
  }

  function watch() {
    if (watching) return;
    watching = true;
    const step = () => {
      if (!videoEl) {
        watching = false;
        rafId = 0;
        return;
      }
      playhead = videoEl.currentTime;
      if (videoEl.paused) {
        playUntil = null;
        watching = false;
        rafId = 0;
        return;
      }
      if (playUntil !== null && videoEl.currentTime >= playUntil) {
        videoEl.pause();
        playUntil = null;
        if (stopTimer !== null) {
          window.clearTimeout(stopTimer);
          stopTimer = null;
        }
        watching = false;
        rafId = 0;
        return;
      }
      // Auto-scroll waveform follow when playhead approaches or leaves window edge
      if (videoEl.currentTime > waveView.end - 0.15 || videoEl.currentTime < waveView.start) {
        followTime = videoEl.currentTime;
      }
      rafId = requestAnimationFrame(step);
    };
    rafId = requestAnimationFrame(step);
  }

  function playSpan(s: number, e: number) {
    if (!videoEl || !(e > s)) return;
    cancelPlayback();
    playUntil = e;

    const stop = () => {
      if (!videoEl) return;
      const left = (e - videoEl.currentTime) * 1000;
      if (!videoEl.paused && left > _LEAD + 10) {
        stopTimer = window.setTimeout(stop, Math.max(20, left - _LEAD));
        return;
      }
      videoEl.pause();
      playUntil = null;
      stopTimer = null;
    };

    const arm = () => {
      pendingArmHandler = null;
      if (stopTimer !== null) window.clearTimeout(stopTimer);
      if (!videoEl) return;
      stopTimer = window.setTimeout(stop, Math.max(20, (e - videoEl.currentTime) * 1000 - _LEAD));
    };

    const begin = () => {
      pendingSeekHandler = null;
      if (!videoEl) return;
      pendingArmHandler = arm;
      videoEl.addEventListener('playing', arm, { once: true });
      void videoEl.play().catch(() => {
        cancelPlayback();
      });
      watch();
    };

    const startSeek = () => {
      if (!videoEl) return;
      if (Math.abs(videoEl.currentTime - s) > 0.004) {
        pendingSeekHandler = begin;
        videoEl.addEventListener('seeked', begin, { once: true });
        videoEl.currentTime = s;
        playhead = s;
      } else {
        begin();
      }
    };

    if (videoEl.readyState >= 1) {
      startSeek();
    } else {
      videoEl.addEventListener('loadedmetadata', startSeek, { once: true });
    }
  }

  function playSelection() {
    if (sourceId === null || !videoEl) return;
    if (!selected) {
      if (addStartNum !== null && addEndNum !== null && addEndNum - addStartNum > 0.02) {
        playSpan(addStartNum, addEndNum);
        return;
      }
      if (videoEl.paused) {
        void videoEl.play().catch(() => {});
      } else {
        videoEl.pause();
      }
      return;
    }
    const start = selStartNum;
    const end = selEndNum;
    if (start === null || end === null || start < 0 || start >= end) {
      setStatus('enter valid start and end times (0 ≤ start < end)', 'err');
      return;
    }
    playSpan(start, end);
  }

  function isSelected(c: RichCorpusClip): boolean {
    return selected !== null && selected.id === c.id && selected.kind === c.kind;
  }

  function applySelectedClip(c: RichCorpusClip) {
    cancelPlayback();
    selected = c;
    wWord = c.word;
    wStart = fmt(c.start_time);
    wEnd = fmt(c.end_time);
    rWord = '';
    rScore = -1;
    seekVideo(c.start_time);
  }

  function selectClip(c: RichCorpusClip) {
    if (isSelected(c)) return;
    if (selected && !mayLeave()) return;
    applySelectedClip(c);
  }

  function updateSelectedSpan(start: number, end: number) {
    wStart = fmt(start);
    wEnd = fmt(end);
  }

  function updateAddSpan(start: number, end: number) {
    aStart = fmt(start);
    aEnd = fmt(end);
  }

  function nudgeStart(delta: number) {
    if (!selected) return;
    const curStart = selStartNum ?? selected.start_time;
    const curEnd = selEndNum ?? selected.end_time;
    const maxStart = Math.max(0, curEnd - 0.005);
    const next = Math.max(0, Math.min(maxStart, Math.round((curStart + delta) * 1000) / 1000));
    wStart = fmt(next);
  }

  function nudgeEnd(delta: number) {
    if (!selected) return;
    const curStart = selStartNum ?? selected.start_time;
    const curEnd = selEndNum ?? selected.end_time;
    const minEnd = curStart + 0.005;
    const next = Math.max(minEnd, Math.round((curEnd + delta) * 1000) / 1000);
    wEnd = fmt(next);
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
      const merged: RichCorpusClip = { ...selected, ...updated };
      clips = clips
        .map((c) => (c.id === merged.id && c.kind === merged.kind ? merged : c))
        .sort((a, b) => a.start_time - b.start_time);
      selected = merged;
      wWord = merged.word;
      wStart = fmt(merged.start_time);
      wEnd = fmt(merged.end_time);
      await loadCorpora();
      void refreshAlign();
      setStatus(`saved “${merged.word}”`, 'ok');
    } catch (e) {
      setStatus(errorText(e), 'err');
    } finally {
      busy = false;
    }
  }

  async function deleteSelected() {
    if (!corpusName || !selected || !$can('corpus.edit') || busy) return;
    const target = selected;
    if (!confirm(`Delete ${target.kind} “${target.word}” (${fmt(target.start_time)}s–${fmt(target.end_time)}s)?`)) {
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
      cancelPlayback();
      clearSelectionState();
      await loadCorpora();
      void refreshAlign();
      setStatus(`deleted “${target.word}”`, 'ok');
    } catch (e) {
      setStatus(errorText(e), 'err');
    } finally {
      busy = false;
    }
  }

  async function setRating(targetWord: string, score: number) {
    if (!corpusName || !selected || !$can('corpus.edit')) return;
    const target = selected;
    const name = corpusName;
    const sid = sourceId;
    const w = targetWord.trim() || target.word;
    try {
      const out = await api.corpora.setClipRating(name, target.id, w, score);
      if (name !== corpusName || sid !== sourceId) return;
      const nextRatings = Array.isArray(out) ? out : normalizeRatings(out.ratings);
      const nextFlags = clipFlags(target).filter((f) => f !== 'downvoted');
      if (nextRatings.some((r) => r.score < 0)) nextFlags.push('downvoted');
      const updated: RichCorpusClip = { ...target, ratings: nextRatings, flags: nextFlags };
      clips = clips.map((c) => (c.id === updated.id && c.kind === updated.kind ? updated : c));
      if (selected && selected.id === updated.id && selected.kind === updated.kind) {
        selected = updated;
      }
      setStatus(`${w}: ${score === 0 ? 'rating cleared' : score > 0 ? `+${score}` : score}`, 'ok');
    } catch (e) {
      setStatus(errorText(e), 'err');
    }
  }

  async function addMissing(kind: 'word' | 'noise') {
    if (!corpusName || sourceId === null || !$can('corpus.edit') || busy) return;
    const word = aWord.trim();
    const start = addStartNum ?? playhead;
    const end = addEndNum ?? Number((start + 0.4).toFixed(3));
    if (!word) {
      setStatus('enter a word or noise label first', 'err');
      return;
    }
    if (start < 0 || start >= end) {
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
      applySelectedClip(created);
      aWord = '';
      aStart = '';
      aEnd = '';
      await loadCorpora();
      void refreshAlign();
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

  async function jumpToDiagnosticClip(clipId: number) {
    if (!corpusName) return;
    if (!mayLeave()) return;
    try {
      const at = await api.corpora.locateClip(corpusName, clipId);
      if (at.source_id !== sourceId) {
        cancelPlayback();
        clearSelectionState();
        sourceId = at.source_id;
        await loadClipsForSource(corpusName, at.source_id, { id: at.id, kind: at.kind }, true);
      } else {
        const want = clips.find((c) => c.id === at.id && c.kind === at.kind);
        if (want) {
          applySelectedClip(want);
          await tick();
          wordRefs[`${want.kind}:${want.id}`]?.scrollIntoView({ block: 'center' });
        }
      }
    } catch (e) {
      setStatus(errorText(e), 'err');
    }
  }

  onMount(() => {
    const onBeforeUnload = (e: BeforeUnloadEvent) => {
      if (isDirty) {
        e.preventDefault();
        e.returnValue = '';
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      if (e.defaultPrevented || target?.isContentEditable) return;
      if (target && ['INPUT', 'SELECT', 'TEXTAREA'].includes(target.tagName)) return;
      if (e.repeat && e.code === 'Space') {
        e.preventDefault();
        return;
      }
      if (e.code === 'Space') {
        e.preventDefault();
        playSelection();
      } else if (e.code === 'Escape') {
        deselect();
      }
    };
    window.addEventListener('beforeunload', onBeforeUnload);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      window.removeEventListener('beforeunload', onBeforeUnload);
      document.removeEventListener('keydown', onKeyDown);
    };
  });

  onDestroy(() => {
    cancelPlayback();
    clearAlignPoll();
    if (rafId) cancelAnimationFrame(rafId);
  });
</script>

<svelte:head><title>corpus editor · YTP Machine</title></svelte:head>

<TopBar />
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
  {#if alignButtonInfo}
    <button
      type="button"
      class="ghost align-btn"
      class:busy={alignButtonInfo.busy}
      disabled={alignButtonInfo.disabled}
      title={alignButtonInfo.title}
      onclick={triggerAlign}
    >
      {alignButtonInfo.label}
    </button>
  {/if}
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
            {diagLoading ? 'checking…' : '⟲ refresh'}
          </button>
          <button type="button" class="ghost" onclick={() => (showDiagnostics = false)}>✕ close</button>
        </div>
      </div>

      {#if diagError}
        <div class="err">{diagError}</div>
      {:else if diagLoading && !diagnostics}
        <div class="hint">Checking corpus health…</div>
      {:else if diagnostics}
        {@const unindexed = diagnostics.unindexed_downloads ?? []}
        {@const negMargins = diagnostics.negative_margins ?? []}
        {@const lowConf = diagnostics.low_confidence_clips ?? []}
        {@const missPron = diagnostics.words_missing_pronunciations ?? []}
        {@const downvoted = diagnostics.downvoted_clips ?? []}
        <div class="diag-grid">
          <div class="stat"><span class="k">clips</span><b>{diagnostics.clips.toLocaleString()}</b></div>
          <div class="stat"><span class="k">words</span><b>{diagnostics.words.toLocaleString()}</b></div>
          <div class="stat"><span class="k">noises</span><b>{diagnostics.noises.toLocaleString()}</b></div>
          <div class="stat"><span class="k">sources</span><b>{diagnostics.sources.toLocaleString()}</b></div>
          <div class="stat"><span class="k">edited</span><b>{diagnostics.edited.toLocaleString()}</b></div>
          <div class="stat"><span class="k">recipes</span><b>{diagnostics.recipes.toLocaleString()}</b></div>
          <div class="stat"><span class="k">boundary reports</span><b>{diagnostics.boundary_reports.toLocaleString()}</b></div>
          <div class="stat" class:bad-card={diagnostics.invalid_clips > 0}>
            <span class="k">invalid clips</span>
            <b class:bad-num={diagnostics.invalid_clips > 0}>{diagnostics.invalid_clips.toLocaleString()}</b>
          </div>
          <div class="stat">
            <span class="k">CTC alignments</span>
            <b class="blue-num">
              {(diagnostics.aligned_clips ?? 0).toLocaleString()}
              <span class="sub-num">({diagnostics.alignment_coverage ?? 0}%)</span>
            </b>
          </div>
          <div class="stat">
            <span class="k">keyframe interval</span>
            <b>
              GOP {diagnostics.corpus_gop ?? 25}
              <span class="sub-num">({Math.round(((diagnostics.corpus_gop ?? 25) / 25) * 1000)}ms)</span>
            </b>
          </div>
          <div class="stat">
            <span class="k">schema version</span>
            <b>v{diagnostics.schema_version ?? 1}</b>
          </div>
          <div class="stat" class:warn-card={unindexed.length > 0}>
            <span class="k">unindexed downloads</span>
            <b class:warn-num={unindexed.length > 0} class:good-num={unindexed.length === 0}>{unindexed.length}</b>
          </div>
          <div class="stat" class:bad-card={negMargins.length > 0}>
            <span class="k">negative margins</span>
            <b class:bad-num={negMargins.length > 0} class:good-num={negMargins.length === 0}>{negMargins.length}</b>
          </div>
          <div class="stat" class:warn-card={lowConf.length > 0}>
            <span class="k">low confidence</span>
            <b class:warn-num={lowConf.length > 0} class:good-num={lowConf.length === 0}>{lowConf.length}</b>
          </div>
          <div class="stat" class:warn-card={missPron.length > 0}>
            <span class="k">missing pronunciation</span>
            <b class:warn-num={missPron.length > 0} class:good-num={missPron.length === 0}>{missPron.length}</b>
          </div>
          <div class="stat" class:warn-card={downvoted.length > 0}>
            <span class="k">downvoted clips</span>
            <b class:warn-num={downvoted.length > 0} class:good-num={downvoted.length === 0}>{downvoted.length}</b>
          </div>
        </div>

        <div class="diag-details">
          {#if diagnostics.missing_files.length > 0}
            <div class="diag-sec">
              <h4 class="bad-num">Missing Source Files ({diagnostics.missing_files.length})</h4>
              <ul class="missing-list">
                {#each diagnostics.missing_files as file (file)}
                  <li><code>{file}</code></li>
                {/each}
              </ul>
            </div>
          {/if}

          {#if unindexed.length > 0}
            <div class="diag-sec">
              <h4 class="warn-num">Unindexed Downloads ({unindexed.length})</h4>
              <ul class="plain-list">
                {#each unindexed as f (f)}
                  <li>{f}</li>
                {/each}
              </ul>
            </div>
          {/if}

          {#if negMargins.length > 0}
            <div class="diag-sec">
              <h4 class="bad-num">Clips with Negative Margins ({negMargins.length})</h4>
              <table class="diag-table">
                <thead>
                  <tr><th>ID</th><th>Word</th><th>Start</th><th>End</th><th>Margin</th><th>Reason</th></tr>
                </thead>
                <tbody>
                  {#each negMargins as m (m.id)}
                    <tr>
                      <td>
                        <button type="button" class="linkish" onclick={() => jumpToDiagnosticClip(m.id)}>#{m.id}</button>
                      </td>
                      <td><b>{m.word}</b></td>
                      <td>{m.start_time}s</td>
                      <td>{m.end_time}s</td>
                      <td class="bad-num">{m.margin}s</td>
                      <td class="muted">{m.reason}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {/if}

          {#if lowConf.length > 0}
            <div class="diag-sec">
              <h4 class="warn-num">Low-Confidence Clips ({lowConf.length})</h4>
              <table class="diag-table">
                <thead>
                  <tr><th>ID</th><th>Word</th><th>Duration</th><th>Reason</th></tr>
                </thead>
                <tbody>
                  {#each lowConf.slice(0, 50) as c (c.id)}
                    <tr>
                      <td>
                        <button type="button" class="linkish" onclick={() => jumpToDiagnosticClip(c.id)}>#{c.id}</button>
                      </td>
                      <td><b>{c.word}</b></td>
                      <td>{(c.end_time - c.start_time).toFixed(3)}s</td>
                      <td class="warn-num">{c.reason}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
              {#if lowConf.length > 50}
                <div class="hint">… and {lowConf.length - 50} more</div>
              {/if}
            </div>
          {/if}

          {#if missPron.length > 0}
            <div class="diag-sec">
              <h4 class="warn-num">Words Missing Pronunciations ({missPron.length})</h4>
              <div class="chip-wrap">
                {#each missPron as w (w)}
                  <a class="word-btn nopron" href="/splice?word={encodeURIComponent(w)}">{w}</a>
                {/each}
              </div>
            </div>
          {/if}

          {#if downvoted.length > 0}
            <div class="diag-sec">
              <h4 class="bad-num">Downvoted Clips ({downvoted.length})</h4>
              <table class="diag-table">
                <thead>
                  <tr><th>Clip ID</th><th>Clip Word</th><th>Target Word</th><th>Score</th></tr>
                </thead>
                <tbody>
                  {#each downvoted as d, i (`${d.clip_id}:${d.target_word}:${i}`)}
                    <tr>
                      <td>
                        <button type="button" class="linkish" onclick={() => jumpToDiagnosticClip(d.clip_id)}>
                          #{d.clip_id}
                        </button>
                      </td>
                      <td>{d.clip_word || '—'}</td>
                      <td><b>{d.target_word}</b></td>
                      <td class="bad-num">{d.score}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {/if}

          {#if diagnostics.missing_files.length === 0 && unindexed.length === 0 && negMargins.length === 0 && lowConf.length === 0 && missPron.length === 0 && downvoted.length === 0}
            <div class="good-num" style="padding:.4rem 0">✓ All corpus diagnostics look healthy!</div>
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
          onplay={watch}
          ontimeupdate={() => {
            if (videoEl) playhead = videoEl.currentTime;
          }}
          onseeked={() => {
            if (videoEl) {
              playhead = videoEl.currentTime;
              if (!selected) followTime = null;
            }
          }}
          onpause={() => {
            playUntil = null;
            if (stopTimer !== null) {
              window.clearTimeout(stopTimer);
              stopTimer = null;
            }
          }}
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
          <label class="toggle">
            <input type="checkbox" bind:checked={spectrogram} />
            spectrogram
          </label>
          <span class="grow2">
            <button type="button" disabled={sourceId === null} onclick={playSelection}>▶ play</button>
            <button
              type="button"
              class="primary"
              disabled={!$can('corpus.edit') || !selected || busy}
              title={!$can('corpus.edit') ? 'Requires corpus.edit permission' : ''}
              onclick={saveSelected}
            >
              {isDirty ? 'save •' : 'save'}
            </button>
          </span>
        </div>

        <WaveformCanvas
          {corpusName}
          {sourceId}
          {zoom}
          {gain}
          {playhead}
          {followTime}
          {spectrogram}
          {clips}
          {selected}
          selStart={selStartNum}
          selEnd={selEndNum}
          addStart={addStartNum}
          addEnd={addEndNum}
          onUpdateSelectedSpan={updateSelectedSpan}
          onUpdateAddSpan={updateAddSpan}
          onSeek={(t) => {
            cancelPlayback();
            seekVideo(t);
          }}
          onZoomChange={(z) => (zoom = z)}
          onViewChange={(v) => (waveView = v)}
        />

        <div class="hint">
          <b>Gain</b> amplifies quiet audio so you can see where a sound really starts and stops; <b>zoom</b> narrows the window around the word.
          <b>Drag the yellow edges</b> to move this word's boundaries, or <b>drag anywhere else</b> to mark out a new clip and name it on the right.
          <b>Click</b> to seek, <b>Ctrl+scroll</b> zooms, <b>Space</b> plays, <b>Esc</b> deselects. Grey lines are neighbouring words, green is the playhead.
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
              {@const flags = clipFlags(c)}
              {@const key = `${c.kind}:${c.id}`}
              <button
                type="button"
                bind:this={wordRefs[key]}
                class="word-btn"
                class:selected={isSelected(c)}
                class:edited={c.edited}
                class:noise={c.kind === 'noise'}
                class:unaligned={flags.includes('not aligned')}
                class:nopron={flags.includes('no pronunciation')}
                class:down={flags.includes('downvoted')}
                class:flag={flags.length > 0}
                onclick={() => selectClip(c)}
                onkeydown={(ev) => {
                  if (ev.key !== 'Enter' && ev.key !== ' ') return;
                  ev.preventDefault();
                  ev.stopPropagation();
                  if (ev.repeat) return;
                  if (!isSelected(c)) selectClip(c);
                  if (ev.key === ' ' && isSelected(c)) playSelection();
                }}
                title="{fmt(c.start_time)}–{fmt(c.end_time)} ({Math.round((c.end_time - c.start_time) * 1000)}ms){flags.length ? '\n' + flags.join(', ') : ''}"
              >
                <span>{c.kind === 'noise' ? `*${c.word}*` : c.word}</span>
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
          <button type="button" class="linkish" onclick={deselect}>deselect (esc)</button>
        {/if}
      </div>
      {#if selected}
        <div class="row">
          <label for="w-word">word</label>
          <input id="w-word" bind:value={wWord} />
        </div>
        <div class="row">
          <label for="w-start">start</label>
          <input id="w-start" type="number" step="0.005" min="0" bind:value={wStart} />
          <span class="nudge">
            <button type="button" onclick={() => nudgeStart(-0.05)}>−50</button>
            <button type="button" onclick={() => nudgeStart(-0.01)}>−10</button>
            <button type="button" onclick={() => nudgeStart(0.01)}>+10</button>
            <button type="button" onclick={() => nudgeStart(0.05)}>+50</button>
          </span>
        </div>
        <div class="row">
          <label for="w-end">end</label>
          <input id="w-end" type="number" step="0.005" min="0" bind:value={wEnd} />
          <span class="nudge">
            <button type="button" onclick={() => nudgeEnd(-0.05)}>−50</button>
            <button type="button" onclick={() => nudgeEnd(-0.01)}>−10</button>
            <button type="button" onclick={() => nudgeEnd(0.01)}>+10</button>
            <button type="button" onclick={() => nudgeEnd(0.05)}>+50</button>
          </span>
        </div>
        <div class="row" style="margin-top:.7rem">
          <button type="button" class="primary" style="flex:1" onclick={playSelection}>▶ play (space)</button>
          <button
            type="button"
            class="primary"
            style="flex:1"
            disabled={!$can('corpus.edit') || busy}
            title={!$can('corpus.edit') ? 'Requires corpus.edit permission' : ''}
            onclick={saveSelected}
          >
            {isDirty ? 'save •' : 'save'}
          </button>
        </div>
        <div class="row">
          <button
            type="button"
            class="danger"
            style="flex:1"
            disabled={!$can('corpus.edit') || busy}
            title={!$can('corpus.edit') ? 'Requires corpus.edit permission' : 'Delete this clip'}
            onclick={deleteSelected}
          >
            delete this clip
          </button>
        </div>

        <div class="meta">
          <div>
            {selected.kind} #{selected.id} · length
            <b>
              {selStartNum !== null && selEndNum !== null && selEndNum > selStartNum
                ? `${Math.round((selEndNum - selStartNum) * 1000)}ms`
                : `${Math.round((selected.end_time - selected.start_time) * 1000)}ms`}
            </b>
          </div>
          {#if selectedNeighbours.prev}
            <div>
              after <b>{selectedNeighbours.prev.word}</b>, gap
              <b>{Math.round((selected.start_time - selectedNeighbours.prev.end_time) * 1000)}ms</b>
            </div>
          {/if}
          {#if selectedNeighbours.next}
            <div>
              before <b>{selectedNeighbours.next.word}</b>, gap
              <b>{Math.round((selectedNeighbours.next.start_time - selected.end_time) * 1000)}ms</b>
            </div>
          {/if}
          {#if clipFlags(selected).length > 0}
            <div class="warn-num">{clipFlags(selected).join(', ')}</div>
          {/if}
        </div>

        {#if selected.kind !== 'noise'}
          <div class="ratings-box">
            <h2 style="margin-top:1.1rem">Splice ratings</h2>
            {#if selectedRatings.length === 0}
              <div class="meta">No ratings — the splicer treats this clip as it finds it.</div>
            {:else}
              <div class="ratings">
                {#each selectedRatings as r (r.word)}
                  <div class="r">
                    <b>{r.word}</b>
                    <span class="s" class:bad={r.score < 0}>{r.score > 0 ? `+${r.score}` : r.score}</span>
                    <button
                      type="button"
                      disabled={!$can('corpus.edit')}
                      title={`set to ${r.score - 1}`}
                      onclick={() => setRating(r.word, r.score - 1)}
                    >
                      −
                    </button>
                    <button
                      type="button"
                      disabled={!$can('corpus.edit')}
                      title={`set to ${r.score + 1}`}
                      onclick={() => setRating(r.word, r.score + 1)}
                    >
                      +
                    </button>
                    <button
                      type="button"
                      disabled={!$can('corpus.edit')}
                      title="clear this rating"
                      onclick={() => setRating(r.word, 0)}
                    >
                      ×
                    </button>
                  </div>
                {/each}
              </div>
            {/if}
            <div class="row" style="margin-top:.45rem">
              <input bind:value={rWord} placeholder="target word" style="flex:1" />
              <input type="number" step="1" bind:value={rScore} style="flex:none;width:4.5rem" />
              <button
                type="button"
                disabled={!$can('corpus.edit')}
                onclick={() => setRating(rWord, Number(rScore) || 0)}
              >
                set
              </button>
            </div>
            <div class="hint" style="margin-top:.35rem">
              A score against the word being <i>built</i>, not this clip's own word: −1 tells the splicer to avoid this clip for that word unless it has nothing else. 0 clears it. Leave the target blank to rate it for its own word.
            </div>
          </div>
        {/if}
      {:else}
        <div class="meta">
          Nothing selected — the waveform follows the video, so you can scrub to a gap and drag out a clip the transcription missed.
        </div>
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
  .diag, .align-btn { padding: .28rem .65rem; font-size: .75rem; border-radius: 7px; color: var(--text); margin-left: .4rem; }
  .diag.active { border-color: var(--yellow); color: var(--yellow); }
  .align-btn.busy { color: var(--green); border-color: #1d4d39; }

  .diag-head { display: flex; align-items: center; justify-content: space-between; gap: .75rem; margin-bottom: .75rem; }
  .diag-head h2 { margin-bottom: 0; color: var(--yellow); }
  .diag-actions { display: flex; gap: .4rem; }
  .diag-actions .ghost { padding: .22rem .6rem; font-size: .72rem; }
  .diag-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(9.5rem, 1fr)); gap: .5rem; margin-bottom: .75rem; }
  .stat { background: var(--raised); border: 1px solid var(--line); border-radius: 8px; padding: .45rem .6rem; display: flex; flex-direction: column; gap: .15rem; }
  .stat.bad-card { border-color: #5a1f1f; }
  .stat.warn-card { border-color: #5a4210; }
  .stat .k { font-size: .68rem; color: var(--dim); text-transform: uppercase; letter-spacing: .5px; }
  .stat b { font-size: .95rem; font-weight: 600; font-variant-numeric: tabular-nums; }
  .sub-num { font-size: .72rem; font-weight: 400; color: var(--dim); margin-left: .2rem; }
  .bad-num { color: var(--red); }
  .warn-num { color: var(--amber); }
  .good-num { color: var(--green); }
  .blue-num { color: var(--blue); }

  .diag-details { max-height: 45vh; overflow-y: auto; display: flex; flex-direction: column; gap: .8rem; font-size: .78rem; }
  .diag-sec h4 { margin: 0 0 .35rem; font-size: .78rem; font-weight: 600; }
  .diag-table { width: 100%; border-collapse: collapse; font-size: .74rem; }
  .diag-table th { color: var(--muted); text-align: left; padding: .2rem .4rem; font-weight: 500; }
  .diag-table td { border-top: 1px solid var(--line); padding: .2rem .4rem; }
  .missing-list { list-style: none; display: flex; flex-wrap: wrap; gap: .35rem; margin: 0; padding: 0; }
  .missing-list code { background: var(--raised); border: 1px solid #5a1f1f; color: var(--red); padding: .15rem .45rem; border-radius: 6px; font-size: .72rem; }
  .plain-list { margin: 0; padding-left: 1.2rem; color: var(--muted); }
  .chip-wrap { display: flex; flex-wrap: wrap; gap: .3rem; }
  .chip-wrap a { text-decoration: none; }

  video { width: 100%; max-height: 42vh; min-height: 8rem; background: #000; border-radius: 8px; display: block; }
  .hint { margin-top: .5rem; }

  .tools { display: flex; gap: 1.1rem; align-items: center; flex-wrap: wrap; margin: .75rem 0 .5rem; }
  .tools label { color: var(--muted); font-size: .72rem; display: flex; gap: .5rem; align-items: center; }
  .tools label.toggle { cursor: pointer; color: var(--text); gap: .35rem; }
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
    padding: .22rem .48rem; font-size: .76rem; border-radius: 7px; gap: .3rem;
    background: var(--raised); border: 1px solid var(--line-2); color: var(--text);
  }
  .word-btn.noise { border-color: #164560; color: var(--blue); font-style: italic; }
  .word-btn.flag { border-color: #5a4210; color: var(--amber); }
  .word-btn.down { border-color: #5a1f1f; color: #ff9a9a; }
  .word-btn.unaligned { border-style: dashed; border-color: #4a4a52; }
  .word-btn.nopron { border-style: dashed; border-color: #5a4210; color: var(--amber); }
  .word-btn.edited { border-color: #5a4210; }
  .word-btn.selected { background: var(--yellow); border-color: var(--yellow); color: #000; font-weight: 700; }
  .badge {
    font-size: .6rem; padding: .02rem .28rem; border-radius: 999px;
    border: 1px solid currentColor; opacity: .85; text-transform: uppercase; letter-spacing: .3px;
  }
  .badge.edited-tag { color: var(--amber); }
  .word-btn.selected .badge.edited-tag { color: #000; }

  .side-head { display: flex; align-items: center; justify-content: space-between; margin-bottom: .75rem; }
  .side-head h2 { margin-bottom: 0; }
  .row { display: flex; gap: .45rem; align-items: center; margin-bottom: .55rem; }
  .row label { color: var(--muted); width: 3.6rem; flex: none; font-size: .75rem; }
  .row input { flex: 1; min-width: 0; }
  .nudge { display: flex; gap: .25rem; }
  .nudge button { padding: .22rem .4rem; font-size: .7rem; border-radius: 6px; }
  .meta { color: var(--muted); line-height: 1.7; font-size: .75rem; }
  .meta b { color: var(--text); font-weight: 500; }
  .ratings { display: flex; flex-direction: column; gap: .3rem; margin-top: .35rem; }
  .ratings .r { display: flex; gap: .35rem; align-items: center; font-size: .76rem; }
  .ratings .r b { flex: 1; font-weight: 500; color: var(--text); }
  .ratings .r .s { color: var(--blue); min-width: 2rem; text-align: right; }
  .ratings .r .s.bad { color: #ff9a9a; }
  .ratings .r button { padding: .05rem .35rem; font-size: .72rem; border-radius: 6px; }
  .status { margin-top: .65rem; min-height: 1.2em; color: var(--muted); }
  .status.ok { color: var(--green); }
  .status.err { color: var(--red); }
</style>
