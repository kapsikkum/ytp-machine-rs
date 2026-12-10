<script lang="ts">
  import { onDestroy, onMount, untrack } from 'svelte';
  import {
    api,
    errorText,
    type ClipRating,
    type RichCorpusDiagnostics,
    type RichCorpusWaveform,
    type RichSpliceLookup,
    type SpectrogramData,
    type SplicePieceResponse,
    type SplicePreviewUnit,
    type SpliceSourceClip,
    type SpliceSourceItem
  } from '#lib/api.ts';
  import { can } from '#lib/auth.ts';
  import TopBar from '#lib/components/TopBar.svelte';
  import type { SpliceRecipe, SpliceRecipeGroup } from '#lib/types.ts';
  import { corpora, selectedVoice } from '#lib/voice.ts';

  type LookupMode = 'strict' | 'loose' | 'desperate';

  const VOWELS = new Set([
    'AA', 'AE', 'AH', 'AO', 'AW', 'AY', 'EH', 'ER', 'EY', 'IH', 'IY', 'OW', 'OY', 'UH', 'UW'
  ]);
  const PAD = 0.15;
  const _LEAD = 30;

  interface Piece {
    id: number;
    key: string;
    phones: string[];
    sourceWord: string;
    clip_id: number | null;
    manualStart: number | null;
    manualEnd: number | null;
    sourcesStatus: 'idle' | 'loading' | 'ready' | 'error';
    sourcesList: SpliceSourceItem[];
    sourcesError: string;
    whereStatus: 'idle' | 'loading' | 'ready' | 'error';
    where: SplicePieceResponse | null;
    whereError: string;
    wfStatus: 'idle' | 'loading' | 'ready' | 'error';
    wf: RichCorpusWaveform | null;
    wfError: string;
    hoverT: number | null;
    hoverFreq: number | null;
  }

  interface DragState {
    pieceId: number;
    edge: 'start' | 'end';
  }

  const current = $derived($corpora.find((c) => c.name === $selectedVoice) ?? $corpora[0]);
  const corpusName = $derived(current?.name ?? '');

  let word = $state('');
  let mode = $state<LookupMode>('strict');
  let gain = $state(2);
  let spectrogram = $state(false);
  let status = $state('');
  let statusKind = $state<'ok' | 'err' | 'warn' | ''>('');

  let showDiag = $state(false);
  let diag = $state<RichCorpusDiagnostics | null>(null);
  let diagLoading = $state(false);
  let diagError = $state('');

  let recipes = $state<SpliceRecipe[]>([]);
  let recipesLoading = $state(false);
  let recipesError = $state('');

  let lookup = $state<RichSpliceLookup | null>(null);
  let lookupLoading = $state(false);
  let cuts = $state<boolean[]>([]);
  let pieces = $state<Piece[]>([]);
  let savedRecipeLoaded = $state(false);
  let saving = $state(false);
  let deleting = $state(false);
  let previewing = $state(false);
  let previewMediaUrl = $state<string | null>(null);
  let previewIsVideo = $state(false);
  let previewUnits = $state<SplicePreviewUnit[]>([]);
  let previewVideoEl = $state<HTMLVideoElement>();

  // Pronunciation editor state
  let pronInput = $state('');
  let pronScope = $state<'all' | 'voice'>('all');
  let pronPreviewPhones = $state<string[] | null>(null);
  let pronPreviewGuessed = $state(false);
  let pronPreviewSkipped = $state(false);
  let pronPreviewError = $state('');
  let pronSaving = $state(false);
  let pronTimer: number | null = null;
  let pronAbort: AbortController | null = null;

  // Raw cut audio audition state
  let srcAudioEl = $state<HTMLAudioElement>();
  let playingPieceId = $state<number | null>(null);
  let playingPlayhead = $state<number | null>(null);
  let lastPieceId = $state<number | null>(null);
  let dragState = $state<DragState | null>(null);

  let stopTimer: number | null = null;
  let playUntil: number | null = null;
  let pendingLoadedHandler: (() => void) | null = null;
  let pendingAudioErrorHandler: (() => void) | null = null;
  let pendingSeekHandler: (() => void) | null = null;
  let pendingArmHandler: (() => void) | null = null;
  let loadedAudioUrl = '';
  let audioRafId = 0;

  let canvasRefs: Record<number, HTMLCanvasElement | undefined> = {};

  let nextPieceId = 1;
  let recipesSeq = 0;
  let diagSeq = 0;
  let lookupSeq = 0;
  let wordContext = 0;
  let urlWordPending = true;

  const pieceControllers = new Map<string, AbortController>();
  let previewAbort: AbortController | null = null;
  let previewBlobUrl: string | null = null;

  function isVowel(ph: string): boolean {
    return VOWELS.has(ph.replace(/\d+$/, '').toUpperCase());
  }

  function clamp(v: number, lo: number, hi: number): number {
    return Math.min(hi, Math.max(lo, v));
  }

  function round4(v: number): number {
    return Math.round(v * 10000) / 10000;
  }

  function fmt(t: number): string {
    return t.toFixed(3);
  }

  function hasNegativeRating(ratings: Record<string, number> | ClipRating[] | undefined): boolean {
    if (!ratings) return false;
    if (Array.isArray(ratings)) return ratings.some((r) => r.score < 0);
    return Object.values(ratings).some((v) => v < 0);
  }

  function cutOf(p: Piece): [number, number] | null {
    if (p.manualStart !== null && p.manualEnd !== null) return [p.manualStart, p.manualEnd];
    if (p.where) return [p.where.start, p.where.end];
    return null;
  }

  function abortPieceRequests() {
    for (const c of pieceControllers.values()) c.abort();
    pieceControllers.clear();
  }

  function abortKey(k: string): AbortController {
    pieceControllers.get(k)?.abort();
    const ctrl = new AbortController();
    pieceControllers.set(k, ctrl);
    return ctrl;
  }

  function cancelRawPlayback() {
    if (stopTimer !== null) {
      window.clearTimeout(stopTimer);
      stopTimer = null;
    }
    playUntil = null;
    if (audioRafId) {
      cancelAnimationFrame(audioRafId);
      audioRafId = 0;
    }
    if (srcAudioEl) {
      if (pendingLoadedHandler) {
        srcAudioEl.removeEventListener('loadedmetadata', pendingLoadedHandler);
        pendingLoadedHandler = null;
      }
      if (pendingAudioErrorHandler) {
        srcAudioEl.removeEventListener('error', pendingAudioErrorHandler);
        pendingAudioErrorHandler = null;
      }
      if (pendingSeekHandler) {
        srcAudioEl.removeEventListener('seeked', pendingSeekHandler);
        pendingSeekHandler = null;
      }
      if (pendingArmHandler) {
        srcAudioEl.removeEventListener('playing', pendingArmHandler);
        pendingArmHandler = null;
      }
      if (!srcAudioEl.paused) srcAudioEl.pause();
    }
    playingPieceId = null;
    playingPlayhead = null;
  }

  function clearPreviewMedia() {
    previewAbort?.abort();
    previewAbort = null;
    if (previewBlobUrl) {
      URL.revokeObjectURL(previewBlobUrl);
      previewBlobUrl = null;
    }
    previewMediaUrl = null;
    previewIsVideo = false;
    previewUnits = [];
  }

  function playRawSpan(sourceId: number, s: number, e: number, pieceId: number | null) {
    if (!corpusName || !srcAudioEl || !(e > s)) return;
    cancelRawPlayback();
    playingPieceId = pieceId;
    playUntil = e;

    const tickLoop = () => {
      if (!srcAudioEl) {
        audioRafId = 0;
        return;
      }
      playingPlayhead = srcAudioEl.currentTime;
      if (playUntil !== null && srcAudioEl.currentTime >= playUntil) {
        srcAudioEl.pause();
        playUntil = null;
      }
      if (pieceId !== null) {
        const p = pieces.find((x) => x.id === pieceId);
        if (p) drawPieceCanvas(p);
      }
      if (!srcAudioEl.paused) {
        audioRafId = requestAnimationFrame(tickLoop);
      } else {
        playingPieceId = null;
        playingPlayhead = null;
        audioRafId = 0;
        if (pieceId !== null) {
          const p = pieces.find((x) => x.id === pieceId);
          if (p) drawPieceCanvas(p);
        }
      }
    };

    const stop = () => {
      if (!srcAudioEl) return;
      const left = (e - srcAudioEl.currentTime) * 1000;
      if (!srcAudioEl.paused && left > _LEAD + 10) {
        stopTimer = window.setTimeout(stop, Math.max(20, left - _LEAD));
        return;
      }
      srcAudioEl.pause();
      playUntil = null;
      stopTimer = null;
    };

    const arm = () => {
      pendingArmHandler = null;
      if (stopTimer !== null) window.clearTimeout(stopTimer);
      if (!srcAudioEl) return;
      stopTimer = window.setTimeout(stop, Math.max(20, (e - srcAudioEl.currentTime) * 1000 - _LEAD));
    };

    const begin = () => {
      pendingSeekHandler = null;
      if (!srcAudioEl) return;
      pendingArmHandler = arm;
      srcAudioEl.addEventListener('playing', arm, { once: true });
      void srcAudioEl.play().catch(() => {
        cancelRawPlayback();
      });
      audioRafId = requestAnimationFrame(tickLoop);
    };

    const seek = () => {
      if (!srcAudioEl) return;
      if (Math.abs(srcAudioEl.currentTime - s) > 0.004) {
        pendingSeekHandler = begin;
        srcAudioEl.addEventListener('seeked', begin, { once: true });
        srcAudioEl.currentTime = s;
      } else {
        begin();
      }
    };

    const url = `${api.corpora.mediaUrl(corpusName, sourceId)}?c=${encodeURIComponent(corpusName)}`;
    if (loadedAudioUrl === url && srcAudioEl.readyState >= 1) {
      seek();
    } else {
      loadedAudioUrl = url;
      const onLoaded = () => {
        if (pendingAudioErrorHandler && srcAudioEl) {
          srcAudioEl.removeEventListener('error', pendingAudioErrorHandler);
        }
        pendingLoadedHandler = null;
        pendingAudioErrorHandler = null;
        seek();
      };
      const onError = () => {
        loadedAudioUrl = '';
        pendingLoadedHandler = null;
        pendingAudioErrorHandler = null;
        cancelRawPlayback();
      };
      pendingLoadedHandler = onLoaded;
      pendingAudioErrorHandler = onError;
      srcAudioEl.src = url;
      srcAudioEl.addEventListener('loadedmetadata', onLoaded, { once: true });
      srcAudioEl.addEventListener('error', onError, { once: true });
      srcAudioEl.load();
    }
  }

  function groupPhones(phonemes: string[], cutFlags: boolean[]): { a: number; b: number; phones: string[] }[] {
    if (phonemes.length === 0) return [];
    const out: { a: number; b: number; phones: string[] }[] = [];
    let startIdx = 0;
    for (let i = 0; i < phonemes.length; i++) {
      if (i === phonemes.length - 1 || cutFlags[i]) {
        out.push({ a: startIdx, b: i + 1, phones: phonemes.slice(startIdx, i + 1) });
        startIdx = i + 1;
      }
    }
    return out;
  }

  interface AlignedSpan {
    a: number;
    b: number;
    phones: string[];
    source: string;
    clip_id: number | null;
    start: number | null;
    end: number | null;
  }

  function alignGroupSpans(
    phonemes: string[],
    groups: {
      phones: string[];
      from?: string | string[];
      clip_id?: number | null;
      start?: number | null;
      end?: number | null;
      at?: number | null;
    }[]
  ): { spans: AlignedSpan[]; contiguous: boolean } {
    const safeGroups = groups.map((g) => ({
      phones: Array.isArray(g?.phones) ? g.phones : [],
      source: Array.isArray(g?.from) ? (g.from[0] ?? '') : (g?.from ?? ''),
      clip_id: g?.clip_id ?? null,
      start: g?.start ?? null,
      end: g?.end ?? null,
      at: typeof g?.at === 'number' ? g.at : null
    }));
    const totalPhones = safeGroups.reduce((sum, g) => sum + g.phones.length, 0);
    const allNonEmpty = safeGroups.every((g) => g.phones.length > 0);
    const hasExplicitGap = safeGroups.some((g, idx) => {
      if (g.at === null) return false;
      let expected = 0;
      for (let i = 0; i < idx; i++) expected += safeGroups[i].phones.length;
      return g.at !== expected;
    });

    if (totalPhones === phonemes.length && allNonEmpty && !hasExplicitGap) {
      let offset = 0;
      const spans: AlignedSpan[] = [];
      for (const g of safeGroups) {
        const n = g.phones.length;
        spans.push({
          a: offset,
          b: offset + n,
          phones: g.phones,
          source: g.source,
          clip_id: g.clip_id,
          start: g.start,
          end: g.end
        });
        offset += n;
      }
      return { spans, contiguous: true };
    }

    const spans: AlignedSpan[] = [];
    let cursor = 0;
    for (const g of safeGroups) {
      const n = g.phones.length;
      if (n === 0) continue;
      let startIdx: number | null = null;
      if (g.at !== null && g.at >= cursor && g.at + n <= phonemes.length) {
        startIdx = g.at;
      } else {
        for (let pos = cursor; pos <= phonemes.length - n; pos++) {
          if (g.phones.every((ph, j) => phonemes[pos + j] === ph)) {
            startIdx = pos;
            break;
          }
        }
        if (startIdx === null && g.at !== null && g.at >= 0 && g.at + n <= phonemes.length) {
          startIdx = g.at;
        }
        if (startIdx === null && cursor + n <= phonemes.length) {
          startIdx = cursor;
        }
      }
      if (startIdx !== null) {
        spans.push({
          a: startIdx,
          b: startIdx + n,
          phones: g.phones,
          source: g.source,
          clip_id: g.clip_id,
          start: g.start,
          end: g.end
        });
        cursor = Math.max(cursor, startIdx + n);
      }
    }
    return { spans, contiguous: false };
  }

  function groupsFromAutoSegments(phonemes: string[], segs: RichSpliceLookup['auto_segments']) {
    return segs.map((seg) => {
      let phs: string[];
      if (Array.isArray(seg.phones) && seg.phones.length > 0) phs = [...seg.phones];
      else if (seg.at !== null && seg.at >= 0 && seg.at < phonemes.length) phs = [phonemes[seg.at]];
      else if (segs.length === 1 && phonemes.length > 0) phs = [...phonemes];
      else phs = [];
      return {
        phones: phs,
        from: seg.word,
        clip_id: seg.clip_id,
        start: null,
        end: null,
        at: seg.at
      };
    });
  }

  function cutsFromGroups(phonemes: string[], groups: { phones: string[]; at?: number | null }[]): boolean[] {
    const { spans, contiguous } = alignGroupSpans(phonemes, groups);
    const next = new Array<boolean>(Math.max(0, phonemes.length - 1)).fill(!contiguous);
    for (const s of spans) {
      if (s.a > 0) next[s.a - 1] = true;
      for (let k = s.a; k < s.b - 1; k++) next[k] = false;
      if (s.b < phonemes.length) next[s.b - 1] = true;
    }
    return next;
  }

  function createPiece(
    key: string,
    phones: string[],
    sourceWord = '',
    clip_id: number | null = null,
    manualStart: number | null = null,
    manualEnd: number | null = null
  ): Piece {
    return {
      id: nextPieceId++,
      key,
      phones: [...phones],
      sourceWord,
      clip_id,
      manualStart,
      manualEnd,
      sourcesStatus: 'idle',
      sourcesList: [],
      sourcesError: '',
      whereStatus: 'idle',
      where: null,
      whereError: '',
      wfStatus: 'idle',
      wf: null,
      wfError: '',
      hoverT: null,
      hoverFreq: null
    };
  }

  async function fetchPieceWaveform(piece: Piece, wantSpectro: boolean) {
    if (!corpusName || !piece.where) return;
    const ctxId = wordContext;
    const name = corpusName;
    const W = piece.where;
    const start = Math.max(0, round4(W.src_start - PAD));
    const end = round4(W.src_end + PAD);
    const duration = Math.max(0.05, round4(end - start));
    const ctrl = abortKey(`wf:${piece.id}`);
    piece.wfStatus = 'loading';
    piece.wfError = '';
    try {
      const data = await api.corpora.waveform(
        name,
        { source_id: W.source_id, start, duration, buckets: 400, spectrogram: wantSpectro },
        ctrl.signal
      );
      if (ctrl.signal.aborted || ctxId !== wordContext || name !== corpusName) return;
      piece.wf = data;
      piece.wfStatus = 'ready';
      drawPieceCanvas(piece);
    } catch (e) {
      if (e instanceof DOMException && e.name === 'AbortError') return;
      if (ctxId !== wordContext || name !== corpusName) return;
      piece.wfStatus = 'error';
      piece.wfError = errorText(e);
    }
  }

  async function fetchPieceBounds(piece: Piece) {
    if (!corpusName || !piece.sourceWord) {
      piece.where = null;
      piece.whereStatus = 'idle';
      piece.wf = null;
      piece.wfStatus = 'idle';
      return;
    }
    const ctxId = wordContext;
    const name = corpusName;
    const ctrl = abortKey(`where:${piece.id}`);
    piece.whereStatus = 'loading';
    piece.whereError = '';
    piece.wfStatus = 'idle';
    piece.wf = null;
    try {
      const res = await api.corpora.splicePiece(
        name,
        {
          phones: piece.phones,
          source: piece.sourceWord,
          clip_id: piece.clip_id,
          start: piece.manualStart,
          end: piece.manualEnd,
          render: false
        },
        ctrl.signal
      );
      if (ctrl.signal.aborted || ctxId !== wordContext || name !== corpusName) return;
      piece.where = res;
      piece.whereStatus = 'ready';
      await fetchPieceWaveform(piece, spectrogram);
    } catch (e) {
      if (e instanceof DOMException && e.name === 'AbortError') return;
      if (ctxId !== wordContext || name !== corpusName) return;
      piece.whereStatus = 'error';
      piece.whereError = errorText(e);
    }
  }

  async function fetchPieceSources(piece: Piece) {
    if (!corpusName || piece.phones.length === 0) return;
    const ctxId = wordContext;
    const name = corpusName;
    const ctrl = abortKey(`src:${piece.id}`);
    piece.sourcesStatus = 'loading';
    piece.sourcesError = '';
    try {
      const res = await api.corpora.spliceSources(name, piece.phones, 30, ctrl.signal);
      if (ctrl.signal.aborted || ctxId !== wordContext || name !== corpusName) return;
      const list = [...(res.sources ?? [])];
      if (piece.sourceWord && !list.some((s) => s.word === piece.sourceWord)) {
        list.unshift({
          word: piece.sourceWord,
          phones: [...piece.phones],
          clips: piece.clip_id !== null ? 1 : 0,
          cuts: 0,
          longest: 0,
          clip_list: piece.clip_id !== null ? [{ id: piece.clip_id, duration: null }] : []
        });
      }
      piece.sourcesList = list;
      piece.sourcesStatus = 'ready';
      if (piece.sourcesList.length > 0) {
        if (!piece.sourceWord) {
          piece.sourceWord = piece.sourcesList[0].word;
          piece.clip_id = null;
          piece.manualStart = null;
          piece.manualEnd = null;
        }
        await fetchPieceBounds(piece);
      } else {
        piece.sourceWord = '';
        piece.clip_id = null;
        piece.where = null;
        piece.wf = null;
      }
    } catch (e) {
      if (e instanceof DOMException && e.name === 'AbortError') return;
      if (ctxId !== wordContext || name !== corpusName) return;
      piece.sourcesStatus = 'error';
      piece.sourcesError = errorText(e);
    }
  }

  function rebuildPieces(
    phonemes: string[],
    cutFlags: boolean[],
    seedPicks?: Map<string, { source: string; clip_id: number | null; start: number | null; end: number | null }>
  ) {
    const prevByKey = new Map<string, Piece>();
    for (const p of pieces) prevByKey.set(p.key, p);

    const groups = groupPhones(phonemes, cutFlags);
    const next: Piece[] = [];
    for (const g of groups) {
      const key = `${g.a}:${g.b}`;
      const seeded = seedPicks?.get(key);
      if (seeded) {
        const p = createPiece(key, g.phones, seeded.source, seeded.clip_id, seeded.start, seeded.end);
        next.push(p);
      } else {
        const existing = prevByKey.get(key);
        if (existing && existing.phones.join(' ') === g.phones.join(' ')) {
          next.push(existing);
        } else {
          next.push(createPiece(key, g.phones));
        }
      }
    }
    pieces = next;
    for (const p of pieces) {
      if (p.sourcesStatus === 'idle') {
        void fetchPieceSources(p);
      }
    }
  }

  function toggleCut(index: number) {
    if (!lookup || index < 0 || index >= cuts.length) return;
    const nextCuts = [...cuts];
    nextCuts[index] = !nextCuts[index];
    cuts = nextCuts;
    savedRecipeLoaded = false;
    rebuildPieces(lookup.phonemes, nextCuts);
  }

  function applyGroupsToPieces(
    phonemes: string[],
    groups: {
      phones: string[];
      from?: string | string[];
      clip_id?: number | null;
      start?: number | null;
      end?: number | null;
      at?: number | null;
    }[]
  ) {
    const { spans } = alignGroupSpans(phonemes, groups);
    const seed = new Map<string, { source: string; clip_id: number | null; start: number | null; end: number | null }>();
    for (const s of spans) {
      seed.set(`${s.a}:${s.b}`, {
        source: s.source,
        clip_id: s.clip_id,
        start: s.start,
        end: s.end
      });
    }
    const nextCuts = cutsFromGroups(phonemes, groups);
    cuts = nextCuts;
    pieces = [];
    rebuildPieces(phonemes, nextCuts, seed);
  }

  // ── pronunciation editor ───────────────────────────────────────────────────
  function syncPronFromLookup(d: RichSpliceLookup) {
    pronInput = d.pron ? d.pron.value : '';
    pronScope = d.pron ? d.pron.scope : 'all';
    pronPreviewError = '';
    pronPreviewGuessed = false;
    if (d.phonemes.length > 0) {
      pronPreviewPhones = [...d.phonemes];
      pronPreviewSkipped = false;
    } else if (d.pron) {
      pronPreviewPhones = [];
      pronPreviewSkipped = true;
    } else {
      pronPreviewPhones = null;
      pronPreviewSkipped = false;
    }
  }

  function onPronInput() {
    if (pronTimer !== null) {
      window.clearTimeout(pronTimer);
      pronTimer = null;
    }
    pronAbort?.abort();
    const val = pronInput.trim();
    if (!val) {
      if (lookup) syncPronFromLookup(lookup);
      return;
    }
    const ctxId = wordContext;
    const targetWord = lookup?.word ?? word.trim();
    const name = corpusName;
    if (!name || !targetWord) return;
    pronTimer = window.setTimeout(async () => {
      const ctrl = new AbortController();
      pronAbort = ctrl;
      try {
        const out = await api.corpora.pronunciationTry(name, targetWord, val, ctrl.signal);
        if (ctrl.signal.aborted || ctxId !== wordContext || pronInput.trim() !== val) return;
        pronPreviewError = '';
        pronPreviewGuessed = out.guessed;
        if (out.phones && out.phones.length > 0) {
          pronPreviewPhones = out.phones;
          pronPreviewSkipped = false;
        } else {
          pronPreviewPhones = [];
          pronPreviewSkipped = true;
        }
      } catch (e) {
        if (e instanceof DOMException && e.name === 'AbortError') return;
        if (ctxId !== wordContext || pronInput.trim() !== val) return;
        pronPreviewPhones = null;
        pronPreviewGuessed = false;
        pronPreviewSkipped = false;
        pronPreviewError = errorText(e);
      }
    }, 250);
  }

  async function savePronunciation() {
    if (!corpusName || !lookup || pronSaving || !$can('corpus.edit')) return;
    const val = pronInput.trim();
    if (!val) return;
    const target = lookup.word;
    const ctxId = wordContext;
    pronSaving = true;
    try {
      const out = await api.corpora.pronunciationSave(corpusName, target, val, pronScope);
      if (ctxId !== wordContext) return;
      await runLookup(target);
      if (statusKind !== 'err') {
        status = `“${target}” is said as ${out.stored} from now on`;
        statusKind = 'ok';
      }
    } catch (e) {
      status = errorText(e);
      statusKind = 'err';
    } finally {
      pronSaving = false;
    }
  }

  async function clearPronunciation() {
    if (!corpusName || !lookup || !lookup.pron || pronSaving || !$can('corpus.edit')) return;
    const target = lookup.word;
    const scope = lookup.pron.scope;
    const ctxId = wordContext;
    pronSaving = true;
    try {
      await api.corpora.pronunciationDelete(corpusName, target, scope);
      if (ctxId !== wordContext) return;
      await runLookup(target);
      if (statusKind !== 'err') {
        status = `“${target}” is back to the dictionary`;
        statusKind = 'ok';
      }
    } catch (e) {
      status = errorText(e);
      statusKind = 'err';
    } finally {
      pronSaving = false;
    }
  }

  // ── lookup, recipes, diagnostics ───────────────────────────────────────────
  async function loadRecipes(name: string): Promise<void> {
    const seq = ++recipesSeq;
    recipesLoading = true;
    recipesError = '';
    try {
      const list = await api.corpora.recipes(name);
      if (seq !== recipesSeq || name !== corpusName) return;
      recipes = Array.isArray(list) ? list.filter((r) => Boolean(r) && typeof r.word === 'string') : [];
    } catch (e) {
      if (seq !== recipesSeq || name !== corpusName) return;
      recipes = [];
      recipesError = errorText(e);
    } finally {
      if (seq === recipesSeq) recipesLoading = false;
    }
  }

  async function loadDiagnostics(name: string): Promise<void> {
    const seq = ++diagSeq;
    diagLoading = true;
    diagError = '';
    try {
      const res = await api.corpora.diagnostics(name);
      if (seq !== diagSeq || name !== corpusName) return;
      diag = res;
    } catch (e) {
      if (seq !== diagSeq || name !== corpusName) return;
      diag = null;
      diagError = errorText(e);
    } finally {
      if (seq === diagSeq) diagLoading = false;
    }
  }

  async function runLookup(overrideWord?: string, fallbackGroups?: SpliceRecipeGroup[]): Promise<void> {
    const q = (overrideWord ?? word).trim();
    if (!q) return;
    if (!corpusName) {
      status = 'No voice selected.';
      statusKind = 'warn';
      return;
    }
    const seq = ++lookupSeq;
    const activeCorpus = corpusName;
    lookupLoading = true;
    status = '';
    statusKind = '';
    clearPreviewMedia();
    cancelRawPlayback();
    abortPieceRequests();
    try {
      const res = await api.corpora.spliceLookup(activeCorpus, q, mode);
      if (seq !== lookupSeq || activeCorpus !== corpusName) return;
      wordContext++;
      lookup = res;
      syncPronFromLookup(res);

      const rawRecipeGroups = res.saved_recipe ?? fallbackGroups ?? null;
      const recipeGroups = Array.isArray(rawRecipeGroups) ? rawRecipeGroups : null;
      const validRecipe =
        Boolean(recipeGroups) &&
        recipeGroups!.length > 0 &&
        recipeGroups!.every((g) => Boolean(g) && Array.isArray(g.phones) && Array.isArray(g.from));
      const spellsMatch =
        validRecipe &&
        recipeGroups!.flatMap((g) => (Array.isArray(g?.phones) ? g.phones : [])).join(' ') === res.phonemes.join(' ');

      if (recipeGroups && recipeGroups.length > 0 && !spellsMatch) {
        status = 'the saved recipe was for another pronunciation, so it is not used: save a new one';
        statusKind = 'err';
      }

      if (spellsMatch && recipeGroups) {
        savedRecipeLoaded = true;
        applyGroupsToPieces(res.phonemes, recipeGroups);
      } else if (
        res.auto_segments.length > 0 &&
        res.auto_segments.some(
          (s) => (Array.isArray(s.phones) && s.phones.length > 0) || (s.at !== null && s.at >= 0 && s.at < res.phonemes.length)
        )
      ) {
        savedRecipeLoaded = false;
        applyGroupsToPieces(res.phonemes, groupsFromAutoSegments(res.phonemes, res.auto_segments));
      } else {
        savedRecipeLoaded = false;
        cuts = new Array<boolean>(Math.max(0, res.phonemes.length - 1)).fill(true);
        pieces = [];
        if (res.phonemes.length > 0) {
          rebuildPieces(res.phonemes, cuts);
        }
      }
    } catch (e) {
      if (seq !== lookupSeq || activeCorpus !== corpusName) return;
      status = errorText(e);
      statusKind = 'err';
    } finally {
      if (seq === lookupSeq) lookupLoading = false;
    }
  }

  function look(e: SubmitEvent): void {
    e.preventDefault();
    void runLookup();
  }

  function pickRecipe(r: SpliceRecipe): void {
    word = r.word;
    void runLookup(r.word, Array.isArray(r.groups) ? r.groups : undefined);
  }

  function loadAutoSegments(): void {
    if (!lookup || lookup.auto_segments.length === 0) return;
    const groups = groupsFromAutoSegments(lookup.phonemes, lookup.auto_segments);
    savedRecipeLoaded = false;
    applyGroupsToPieces(lookup.phonemes, groups);
    status = `Loaded ${groups.length} auto-splicer ${groups.length === 1 ? 'segment' : 'segments'} into pieces.`;
    statusKind = '';
  }

  function chooseSourceWord(piece: Piece, nextWord: string) {
    piece.sourceWord = nextWord;
    piece.clip_id = null;
    piece.manualStart = null;
    piece.manualEnd = null;
    savedRecipeLoaded = false;
    void fetchPieceBounds(piece);
  }

  function chooseClipId(piece: Piece, clipId: number | null) {
    piece.clip_id = clipId;
    piece.manualStart = null;
    piece.manualEnd = null;
    savedRecipeLoaded = false;
    void fetchPieceBounds(piece);
  }

  async function auditionClipOption(piece: Piece, clipId: number | null) {
    if (!corpusName || !piece.sourceWord) return;
    try {
      const where = await api.corpora.splicePiece(corpusName, {
        phones: piece.phones,
        source: piece.sourceWord,
        clip_id: clipId,
        start: clipId === piece.clip_id ? piece.manualStart : null,
        end: clipId === piece.clip_id ? piece.manualEnd : null,
        render: false
      });
      playRawSpan(where.source_id, where.start, where.end, null);
    } catch (e) {
      status = errorText(e);
      statusKind = 'err';
    }
  }

  function resetAutomaticCut(piece: Piece) {
    piece.manualStart = null;
    piece.manualEnd = null;
    savedRecipeLoaded = false;
    void fetchPieceBounds(piece);
  }

  // ── piece canvas drawing (waveform + spectrogram) ──────────────────────────
  function spectrogramColor(v: number): string {
    if (v <= 0.02) return '#090a10';
    const val = Math.min(1, Math.max(0, v));
    if (val < 0.25) {
      const t = val / 0.25;
      return `rgb(${Math.round(20 + 35 * t)}, ${Math.round(15 + 20 * t)}, ${Math.round(45 + 110 * t)})`;
    } else if (val < 0.5) {
      const t = (val - 0.25) / 0.25;
      return `rgb(${Math.round(55 + 140 * t)}, ${Math.round(35 + 25 * t)}, ${Math.round(155 - 45 * t)})`;
    } else if (val < 0.75) {
      const t = (val - 0.5) / 0.25;
      return `rgb(${Math.round(195 + 60 * t)}, ${Math.round(60 + 110 * t)}, ${Math.round(110 - 100 * t)})`;
    } else {
      const t = (val - 0.75) / 0.25;
      return `rgb(255, ${Math.round(170 + 85 * t)}, ${Math.round(10 + 245 * t)})`;
    }
  }

  function drawSpectrogram(ctx: CanvasRenderingContext2D, data: SpectrogramData, w: number, h: number) {
    const rows = data.values;
    const nFreq = data.bins || (rows[0]?.length ?? 0);
    if (!rows.length || !nFreq) return;
    const colW = Math.max(1, w / rows.length);
    const rowH = h / nFreq;
    const dbSpan = Math.max(1, (data.db_max ?? 0) - (data.db_min ?? -80));
    const boost = (20 * Math.log10(Math.max(0.01, gain))) / dbSpan;
    for (let i = 0; i < rows.length; i++) {
      const row = rows[i];
      const rx = (i * w) / rows.length;
      for (let f = 0; f < row.length; f++) {
        const val = row[f];
        ctx.fillStyle = spectrogramColor(val === 0 ? 0 : Math.min(1, Math.max(0, val + boost)));
        ctx.fillRect(rx, h - (f + 1) * rowH, colW, Math.ceil(rowH));
      }
    }

    const maxHz = data.max_hz || 8000;
    ctx.strokeStyle = 'rgba(255,255,255,0.15)';
    ctx.lineWidth = 1;
    ctx.setLineDash([2, 4]);
    for (const fHz of [2000, 4000, 6000]) {
      if (fHz >= maxHz) continue;
      const y = h - (fHz / maxHz) * h;
      ctx.beginPath();
      ctx.moveTo(0, y);
      ctx.lineTo(w, y);
      ctx.stroke();
      ctx.fillStyle = 'rgba(255,255,255,0.45)';
      ctx.font = '9px "Roboto Mono", monospace';
      ctx.textAlign = 'left';
      ctx.fillText(`${fHz / 1000}k`, w - 24, y - 2);
    }
    ctx.setLineDash([]);
  }

  function drawPieceCanvas(piece: Piece) {
    const c = canvasRefs[piece.id];
    const wf = piece.wf;
    const W = piece.where;
    if (!c || !wf || !W || !(wf.duration > 0)) return;
    const w = c.clientWidth;
    const h = c.clientHeight;
    if (w <= 0 || h <= 0) return;

    const dpr = window.devicePixelRatio || 1;
    const tw = Math.round(w * dpr);
    const th = Math.round(h * dpr);
    if (c.width !== tw || c.height !== th) {
      c.width = tw;
      c.height = th;
    }

    const ctx = c.getContext('2d');
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    const wfStart = wf.start;
    const wfDur = wf.duration;
    const wfEnd = wfStart + wfDur;
    const x = (t: number) => ((t - wfStart) / wfDur) * w;
    const cut = cutOf(piece);
    const s = cut ? cut[0] : W.start;
    const e = cut ? cut[1] : W.end;

    ctx.fillStyle = '#0b0b0c';
    ctx.fillRect(0, 0, w, h);

    if (spectrogram && wf.spectrogram?.values?.length) {
      drawSpectrogram(ctx, wf.spectrogram, w, h);
      ctx.fillStyle = 'rgba(0,0,0,0.45)';
      const sx0 = Math.max(0, x(W.src_start));
      const sx1 = Math.min(w, x(W.src_end));
      ctx.fillRect(0, 0, sx0, h);
      ctx.fillRect(sx1, 0, Math.max(0, w - sx1), h);
    } else {
      ctx.fillStyle = 'rgba(255,255,255,0.035)';
      const sx0 = Math.max(0, x(W.src_start));
      const sx1 = Math.min(w, x(W.src_end));
      ctx.fillRect(0, 0, sx0, h);
      ctx.fillRect(sx1, 0, Math.max(0, w - sx1), h);

      ctx.strokeStyle = '#25252a';
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(0, h / 2);
      ctx.lineTo(w, h / 2);
      ctx.stroke();

      const peaks = wf.peaks;
      const n = peaks.length;
      if (n > 0) {
        const midY = h / 2;
        const ampH = h * 0.46;
        const barW = Math.max(1, w / n);
        for (let i = 0; i < n; i++) {
          const t = wfStart + (i / n) * wfDur;
          const [minV, maxV] = peaks[i];
          const yTop = midY - clamp(maxV * gain, -1, 1) * ampH;
          const yBot = midY - clamp(minV * gain, -1, 1) * ampH;
          ctx.fillStyle = t >= s && t <= e ? '#3b8a5e' : '#1d3b2a';
          ctx.fillRect((i / n) * w, yTop, barW, Math.max(1, yBot - yTop));
        }
      }
    }

    // Clip src_start / src_end bounds
    ctx.strokeStyle = '#3a3a3a';
    ctx.lineWidth = 1;
    for (const t of [W.src_start, W.src_end]) {
      const px = x(t);
      if (px >= 0 && px <= w) {
        ctx.beginPath();
        ctx.moveTo(px, 0);
        ctx.lineTo(px, h);
        ctx.stroke();
      }
    }

    // Selected cut region + yellow grips
    ctx.fillStyle = 'rgba(255,229,0,0.12)';
    ctx.fillRect(x(s), 0, Math.max(1, x(e) - x(s)), h);
    ctx.strokeStyle = '#ffe500';
    ctx.fillStyle = '#ffe500';
    ctx.lineWidth = 2;
    for (const t of [s, e]) {
      const px = x(t);
      ctx.beginPath();
      ctx.moveTo(px, 0);
      ctx.lineTo(px, h);
      ctx.stroke();
      ctx.fillRect(px - 3, 0, 6, 7);
      ctx.fillRect(px - 3, h - 7, 6, 7);
    }

    // Playhead when auditioning this piece
    if (playingPieceId === piece.id && playingPlayhead !== null && playingPlayhead >= wfStart && playingPlayhead <= wfEnd) {
      const px = x(playingPlayhead);
      ctx.strokeStyle = '#00ff88';
      ctx.lineWidth = 1.5;
      ctx.beginPath();
      ctx.moveTo(px, 0);
      ctx.lineTo(px, h);
      ctx.stroke();
    }

    // Hover crosshair + time/Hz tooltip
    if (piece.hoverT !== null && piece.hoverT >= wfStart && piece.hoverT <= wfEnd) {
      const px = x(piece.hoverT);
      let label = `${fmt(piece.hoverT)}s`;
      if (spectrogram && piece.hoverFreq !== null) {
        label += ` · ${Math.round(piece.hoverFreq)} Hz`;
      }
      ctx.strokeStyle = 'rgba(232,232,232,0.55)';
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(px, 0);
      ctx.lineTo(px, h);
      ctx.stroke();
      ctx.font = '11px "Roboto Mono", monospace';
      const lw = ctx.measureText(label).width + 8;
      const lx = Math.min(w - lw, Math.max(0, px + 4));
      ctx.fillStyle = 'rgba(0,0,0,0.75)';
      ctx.fillRect(lx, 2, lw, 15);
      ctx.fillStyle = '#e8e8e8';
      ctx.textAlign = 'left';
      ctx.fillText(label, lx + 4, 13);
    }
  }

  function pieceTimeAt(e: PointerEvent, piece: Piece): number | null {
    const c = canvasRefs[piece.id];
    const wf = piece.wf;
    if (!c || !wf || !(wf.duration > 0)) return null;
    const rect = c.getBoundingClientRect();
    const frac = clamp((e.clientX - rect.left) / Math.max(1, rect.width), 0, 1);
    return wf.start + frac * wf.duration;
  }

  function hitPieceEdge(e: PointerEvent, piece: Piece): 'start' | 'end' | null {
    const c = canvasRefs[piece.id];
    const wf = piece.wf;
    const cut = cutOf(piece);
    if (!c || !wf || !cut || !(wf.duration > 0)) return null;
    const rect = c.getBoundingClientRect();
    const px = (t: number) => ((t - wf.start) / wf.duration) * rect.width;
    const mx = e.clientX - rect.left;
    const ds = Math.abs(px(cut[0]) - mx);
    const de = Math.abs(px(cut[1]) - mx);
    if (Math.min(ds, de) > 7) return null;
    return ds <= de ? 'start' : 'end';
  }

  function onCanvasPointerDown(e: PointerEvent, piece: Piece) {
    if (e.button !== 0 || !piece.wf || !piece.where) return;
    lastPieceId = piece.id;
    const edge = hitPieceEdge(e, piece);
    const c = canvasRefs[piece.id];
    if (edge && c) {
      dragState = { pieceId: piece.id, edge };
      c.setPointerCapture(e.pointerId);
      e.preventDefault();
      return;
    }
    const t = pieceTimeAt(e, piece);
    const cut = cutOf(piece);
    if (t !== null && cut) {
      const endT = t < cut[1] ? cut[1] : t + 0.4;
      playRawSpan(piece.where.source_id, t, endT, piece.id);
    }
  }

  function onCanvasPointerMove(e: PointerEvent, piece: Piece) {
    const c = canvasRefs[piece.id];
    const wf = piece.wf;
    const W = piece.where;
    if (!c || !wf || !W) return;
    const t = pieceTimeAt(e, piece);
    const rect = c.getBoundingClientRect();
    const maxHz = wf.spectrogram?.max_hz || 8000;
    piece.hoverT = t;
    piece.hoverFreq = clamp((1 - (e.clientY - rect.top) / Math.max(1, rect.height)) * maxHz, 0, maxHz);

    if (dragState && dragState.pieceId === piece.id && t !== null) {
      const cut = cutOf(piece) ?? [W.start, W.end];
      let [s, en] = cut;
      if (dragState.edge === 'start') {
        s = clamp(t, W.src_start, Math.max(W.src_start, en - 0.02));
      } else {
        en = clamp(t, Math.min(W.src_end, s + 0.02), W.src_end);
      }
      piece.manualStart = round4(s);
      piece.manualEnd = round4(en);
      piece.clip_id = W.clip_id;
      savedRecipeLoaded = false;
    } else {
      c.style.cursor = hitPieceEdge(e, piece) ? 'ew-resize' : 'pointer';
    }
    drawPieceCanvas(piece);
  }

  function onCanvasPointerUp(e: PointerEvent, piece: Piece) {
    const c = canvasRefs[piece.id];
    if (c && c.hasPointerCapture(e.pointerId)) {
      c.releasePointerCapture(e.pointerId);
    }
    if (dragState && dragState.pieceId === piece.id) {
      dragState = null;
      drawPieceCanvas(piece);
    }
  }

  function onCanvasPointerLeave(piece: Piece) {
    piece.hoverT = null;
    piece.hoverFreq = null;
    drawPieceCanvas(piece);
  }

  // Redraw canvases whenever gain or spectrogram changes
  $effect(() => {
    void gain;
    const wantSpectro = spectrogram;
    for (const p of pieces) {
      if (wantSpectro && p.where && p.wf && !p.wf.spectrogram && p.wfStatus !== 'loading') {
        void fetchPieceWaveform(p, true);
      } else {
        drawPieceCanvas(p);
      }
    }
  });

  // ── preview & recipe save/delete ───────────────────────────────────────────
  const allPiecesReady = $derived(
    pieces.length > 0 &&
      pieces.every((p) => !!p.sourceWord && cutOf(p) !== null && (p.clip_id ?? p.where?.clip_id ?? null) !== null)
  );

  const canSaveRecipe = $derived(
    $can('corpus.edit') && !!corpusName && !!lookup && allPiecesReady
  );

  const savedRecipeExists = $derived(
    !!lookup &&
      (lookup.saved_recipe !== null ||
        recipes.some((r) => r.word.toLowerCase() === lookup!.word.toLowerCase()))
  );

  const canForgetRecipe = $derived($can('corpus.edit') && !!corpusName && !!lookup && savedRecipeExists);

  async function hearAll() {
    if (!corpusName || !lookup || previewing) return;
    const missing = pieces.find(
      (p) => !p.sourceWord || cutOf(p) === null || (p.clip_id ?? p.where?.clip_id ?? null) === null
    );
    if (missing) {
      status = `still looking up what can supply ${missing.phones.join('-')}`;
      statusKind = 'err';
      return;
    }
    cancelRawPlayback();
    clearPreviewMedia();
    const ctrl = new AbortController();
    previewAbort = ctrl;
    previewing = true;
    status = 'cutting…';
    statusKind = '';

    const groups = pieces.map((p) => ({
      phones: p.phones,
      source: p.sourceWord,
      from: [p.sourceWord],
      clip_id: p.clip_id ?? p.where?.clip_id ?? null,
      start: p.manualStart ?? p.where?.start ?? null,
      end: p.manualEnd ?? p.where?.end ?? null
    }));
    const segments = pieces
      .map((p) => {
        const cid = p.clip_id ?? p.where?.clip_id ?? null;
        const cut = cutOf(p);
        if (cid === null || !cut || !(cut[1] > cut[0])) return null;
        return {
          clip_id: cid,
          start: cut[0],
          end: cut[1],
          from: p.sourceWord,
          phones: p.phones,
          fell_back: Boolean(p.where?.fell_back)
        };
      })
      .filter(
        (
          x
        ): x is {
          clip_id: number;
          start: number;
          end: number;
          from: string;
          phones: string[];
          fell_back: boolean;
        } => x !== null
      );

    try {
      const res = await api.corpora.splicePreviewMedia(
        corpusName,
        { word: lookup.word, mode, groups, segments },
        ctrl.signal
      );
      if (ctrl.signal.aborted) return;

      if (res.kind === 'json') {
        previewUnits = res.units;
        if (res.url) {
          previewMediaUrl = res.url;
          previewIsVideo = true;
        }
        const anyFallback = res.units.some((u) => u.fell_back);
        if (res.units.length > 0) {
          status = res.units
            .map(
              (u) =>
                `${u.phones.join('-')} from ${u.from}${u.fell_back ? ' (WHOLE WORD)' : ''} (${Math.round(u.duration * 1000)}ms)`
            )
            .join('  +  ');
          statusKind = anyFallback ? 'err' : 'ok';
        } else {
          status = 'preview ready';
          statusKind = 'ok';
        }
      } else {
        previewBlobUrl = URL.createObjectURL(res.blob);
        previewMediaUrl = previewBlobUrl;
        previewIsVideo = res.kind === 'video';
        previewUnits = res.units ?? [];
        const anyFallback = Boolean(res.fellBack) || previewUnits.some((u) => u.fell_back);
        if (previewUnits.length > 0) {
          status = previewUnits
            .map(
              (u) =>
                `${u.phones.join('-')} from ${u.from}${u.fell_back ? ' (WHOLE WORD)' : ''} (${Math.round(u.duration * 1000)}ms)`
            )
            .join('  +  ');
          statusKind = anyFallback ? 'err' : 'ok';
        } else {
          status = anyFallback ? 'preview ready (some pieces fell back to whole word)' : 'preview ready';
          statusKind = anyFallback ? 'warn' : 'ok';
        }
      }
      if (previewVideoEl && previewMediaUrl) {
        previewVideoEl.load();
        void previewVideoEl.play().catch(() => {});
      }
    } catch (e) {
      if (e instanceof DOMException && e.name === 'AbortError') return;
      status = errorText(e);
      statusKind = 'err';
    } finally {
      previewing = false;
    }
  }

  async function saveCurrentRecipe(): Promise<void> {
    if (!canSaveRecipe || !lookup || !corpusName || saving) return;
    const targetCorpus = corpusName;
    const targetWord = word.trim() || lookup.word;
    const groups: SpliceRecipeGroup[] = pieces.map((p) => ({
      phones: p.phones,
      from: p.sourceWord ? [p.sourceWord] : [],
      ...(p.clip_id !== null ? { clip_id: p.clip_id } : {}),
      ...(p.manualStart !== null && p.manualEnd !== null ? { start: p.manualStart, end: p.manualEnd } : {})
    }));
    saving = true;
    status = `Saving recipe for “${targetWord}”…`;
    statusKind = '';
    try {
      await api.corpora.saveRecipe(targetCorpus, targetWord, groups);
      if (targetCorpus !== corpusName) return;
      if (lookup) {
        lookup = { ...lookup, word: targetWord, saved_recipe: groups };
      }
      savedRecipeLoaded = true;
      await loadRecipes(targetCorpus);
      status = `saved — “${targetWord}” will be built this way from now on`;
      statusKind = 'ok';
    } catch (e) {
      if (targetCorpus !== corpusName) return;
      status = errorText(e);
      statusKind = 'err';
    } finally {
      saving = false;
    }
  }

  async function forgetCurrentRecipe(): Promise<void> {
    if (!canForgetRecipe || !lookup || !corpusName || deleting) return;
    const targetCorpus = corpusName;
    const targetWord = lookup.word;
    deleting = true;
    status = `Removing saved recipe for “${targetWord}”…`;
    statusKind = '';
    try {
      await api.corpora.deleteRecipe(targetCorpus, targetWord);
      if (targetCorpus !== corpusName) return;
      if (lookup && lookup.word.toLowerCase() === targetWord.toLowerCase()) {
        lookup = { ...lookup, saved_recipe: null };
      }
      savedRecipeLoaded = false;
      await loadRecipes(targetCorpus);
      status = `“${targetWord}” is back to being searched for`;
      statusKind = 'ok';
    } catch (e) {
      if (targetCorpus !== corpusName) return;
      status = errorText(e);
      statusKind = 'err';
    } finally {
      deleting = false;
    }
  }

  // Reset corpus-scoped state and load saved recipes (plus ?word= auto-lookup once)
  $effect(() => {
    const name = corpusName;
    untrack(() => {
      lookupSeq++;
      diagSeq++;
      wordContext++;
      cancelRawPlayback();
      loadedAudioUrl = '';
      clearPreviewMedia();
      abortPieceRequests();
      dragState = null;
      lookup = null;
      lookupLoading = false;
      cuts = [];
      pieces = [];
      savedRecipeLoaded = false;
      diag = null;
      diagError = '';
      diagLoading = false;
      status = '';
      statusKind = '';
      recipes = [];
      recipesError = '';

      if (name) {
        void loadRecipes(name);
        if (urlWordPending && typeof window !== 'undefined') {
          urlWordPending = false;
          const wanted = new URLSearchParams(window.location.search).get('word')?.trim();
          if (wanted) {
            word = wanted;
            void runLookup(wanted);
          }
        } else if (word.trim()) {
          void runLookup();
        }
      } else {
        recipesSeq++;
        recipesLoading = false;
      }
    });
  });

  // Fetch diagnostics whenever the diagnostics drawer opens or corpus changes while open.
  $effect(() => {
    const name = corpusName;
    if (!showDiag || !name) return;
    void loadDiagnostics(name);
  });

  onMount(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      if (target && ['INPUT', 'SELECT', 'TEXTAREA'].includes(target.tagName)) return;
      if (e.code === 'Space' && lastPieceId !== null) {
        const p = pieces.find((x) => x.id === lastPieceId);
        const cut = p ? cutOf(p) : null;
        if (p && p.where && cut) {
          e.preventDefault();
          playRawSpan(p.where.source_id, cut[0], cut[1], p.id);
        }
      }
    };
    const onResize = () => {
      for (const p of pieces) drawPieceCanvas(p);
    };
    document.addEventListener('keydown', onKeyDown);
    window.addEventListener('resize', onResize);
    return () => {
      document.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('resize', onResize);
    };
  });

  onDestroy(() => {
    cancelRawPlayback();
    clearPreviewMedia();
    abortPieceRequests();
    pronAbort?.abort();
    if (pronTimer !== null) window.clearTimeout(pronTimer);
  });
</script>

<svelte:head><title>splice editor · YTP Machine</title></svelte:head>

<TopBar>
  <button
    type="button"
    class="ghost diag-btn"
    class:active={showDiag}
    onclick={() => (showDiag = !showDiag)}
    title="Check corpus health and view diagnostic metrics"
  >
    health &amp; diagnostics
  </button>
</TopBar>

<div class="page">
  {#if showDiag}
    <div class="panel diag">
      <div class="diag-head">
        <h2>Corpus Health &amp; Diagnostics {#if corpusName}— {corpusName}{/if}</h2>
        <div class="diag-actions">
          <button type="button" class="ghost sm" disabled={diagLoading || !corpusName} onclick={() => corpusName && loadDiagnostics(corpusName)}>
            {diagLoading ? 'checking…' : '⟲ Refresh'}
          </button>
          <button type="button" class="ghost sm" onclick={() => (showDiag = false)}>✕ Close</button>
        </div>
      </div>
      {#if !corpusName}
        <p class="meta">No voice selected.</p>
      {:else if diagLoading && !diag}
        <p class="meta">Loading diagnostics…</p>
      {:else if diagError}
        <p class="err">{diagError}</p>
      {:else if diag}
        {@const unindexed = diag.unindexed_downloads ?? []}
        {@const negMargins = diag.negative_margins ?? []}
        {@const lowConf = diag.low_confidence_clips ?? []}
        {@const missPron = diag.words_missing_pronunciations ?? []}
        {@const downvoted = diag.downvoted_clips ?? []}
        <div class="diag-grid">
          <div class="diag-stat"><span class="k">clips</span><b>{diag.clips.toLocaleString()}</b></div>
          <div class="diag-stat"><span class="k">words</span><b>{diag.words.toLocaleString()}</b></div>
          <div class="diag-stat"><span class="k">noises</span><b>{diag.noises.toLocaleString()}</b></div>
          <div class="diag-stat"><span class="k">sources</span><b>{diag.sources.toLocaleString()}</b></div>
          <div class="diag-stat"><span class="k">edited</span><b>{diag.edited.toLocaleString()}</b></div>
          <div class="diag-stat"><span class="k">recipes</span><b>{diag.recipes.toLocaleString()}</b></div>
          <div class="diag-stat" class:bad-stat={diag.invalid_clips > 0}>
            <span class="k">invalid clips</span><b>{diag.invalid_clips.toLocaleString()}</b>
          </div>
          <div class="diag-stat" class:warn-stat={unindexed.length > 0}>
            <span class="k">unindexed downloads</span>
            <b class:warn-num={unindexed.length > 0} class:good-num={unindexed.length === 0}>{unindexed.length}</b>
          </div>
          <div class="diag-stat" class:bad-stat={negMargins.length > 0}>
            <span class="k">negative margins</span>
            <b class:bad-num={negMargins.length > 0} class:good-num={negMargins.length === 0}>{negMargins.length}</b>
          </div>
          <div class="diag-stat" class:warn-stat={lowConf.length > 0}>
            <span class="k">low confidence</span>
            <b class:warn-num={lowConf.length > 0} class:good-num={lowConf.length === 0}>{lowConf.length}</b>
          </div>
          <div class="diag-stat" class:warn-stat={missPron.length > 0}>
            <span class="k">missing pronunciation</span>
            <b class:warn-num={missPron.length > 0} class:good-num={missPron.length === 0}>{missPron.length}</b>
          </div>
          <div class="diag-stat" class:warn-stat={downvoted.length > 0}>
            <span class="k">downvoted clips</span>
            <b class:warn-num={downvoted.length > 0} class:good-num={downvoted.length === 0}>{downvoted.length}</b>
          </div>
        </div>

        <div class="diag-details">
          {#if diag.missing_files.length > 0}
            <div class="diag-sec">
              <h4 class="bad-num">Missing Files ({diag.missing_files.length})</h4>
              <ul class="diag-list bad-num">
                {#each diag.missing_files as file (file)}
                  <li><code>{file}</code></li>
                {/each}
              </ul>
            </div>
          {/if}
          {#if unindexed.length > 0}
            <div class="diag-sec">
              <h4 class="warn-num">Unindexed Downloads ({unindexed.length})</h4>
              <ul class="diag-list">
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
                <thead><tr><th>ID</th><th>Word</th><th>Start</th><th>End</th><th>Margin</th><th>Reason</th></tr></thead>
                <tbody>
                  {#each negMargins as m (m.id)}
                    <tr>
                      <td><a href="/editor?clip={m.id}&word={encodeURIComponent(m.word)}">#{m.id}</a></td>
                      <td><b>{m.word}</b></td>
                      <td>{m.start_time}s</td>
                      <td>{m.end_time}s</td>
                      <td class="bad-num">{m.margin}s</td>
                      <td class="meta">{m.reason}</td>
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
                <thead><tr><th>ID</th><th>Word</th><th>Duration</th><th>Reason</th></tr></thead>
                <tbody>
                  {#each lowConf.slice(0, 50) as c (c.id)}
                    <tr>
                      <td><a href="/editor?clip={c.id}&word={encodeURIComponent(c.word)}">#{c.id}</a></td>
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
                {#each missPron as mw (mw)}
                  <button
                    type="button"
                    class="nopron-chip"
                    onclick={() => {
                      word = mw;
                      void runLookup(mw);
                    }}
                  >
                    {mw}
                  </button>
                {/each}
              </div>
            </div>
          {/if}
          {#if downvoted.length > 0}
            <div class="diag-sec">
              <h4 class="bad-num">Downvoted Clips ({downvoted.length})</h4>
              <table class="diag-table">
                <thead><tr><th>Clip ID</th><th>Clip Word</th><th>Target Word</th><th>Score</th></tr></thead>
                <tbody>
                  {#each downvoted as d, i (`${d.clip_id}:${d.target_word}:${i}`)}
                    <tr>
                      <td><a href="/editor?clip={d.clip_id}">#{d.clip_id}</a></td>
                      <td>{d.clip_word || '—'}</td>
                      <td><b>{d.target_word}</b></td>
                      <td class="bad-num">{d.score}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {/if}
          {#if diag.missing_files.length === 0 && unindexed.length === 0 && negMargins.length === 0 && lowConf.length === 0 && missPron.length === 0 && downvoted.length === 0}
            <div class="good-num" style="padding:.4rem 0">✓ All corpus diagnostics look healthy!</div>
          {/if}
        </div>
      {/if}
    </div>
  {/if}

  <div class="layout">
    <div>
      <div class="panel">
        <form class="row" onsubmit={look}>
          <input bind:value={word} placeholder="a word to build" style="flex:1" class="word" />
          <select
            bind:value={mode}
            onchange={() => {
              if (lookup) void runLookup();
            }}
            title="strict uses only known pronunciations; loose allows near-enough phonemes; desperate will skip a sound it cannot find"
          >
            <option value="strict">strict</option>
            <option value="loose">loose</option>
            <option value="desperate">desperate</option>
          </select>
          <button class="primary" type="submit" disabled={!corpusName || !word.trim() || lookupLoading}>
            {lookupLoading ? 'looking up…' : 'look up'}
          </button>
        </form>

        <div class="meta summary">
          {#if !lookup}
            Type a word. You get the sounds it needs, what the splicer currently does with it, and every word in the corpus that could supply each piece.
          {:else if lookup.phonemes.length === 0}
            <b>{lookup.word}</b> has no known pronunciation, so it cannot be spliced at all. Give it one just below.
          {:else}
            <b>{lookup.word}</b> needs <b>{lookup.phonemes.length}</b> sounds.
            {#if lookup.exact_total && lookup.exact_total > 0}
              The corpus already has <b>{lookup.exact_total}</b> clip{lookup.exact_total === 1 ? '' : 's'} of it said outright, so nothing here will be used unless those are deleted — the splicer only builds words it does not have.
            {/if}
            {#if lookup.known === false}
              Its pronunciation is a guess, not a dictionary entry.
            {/if}
            {#if savedRecipeLoaded}
              It has a <b>saved recipe</b>, loaded below.
            {:else if savedRecipeExists}
              It has a <b>saved recipe</b>.
            {/if}
          {/if}
        </div>

        <div class="phones">
          {#if lookup && lookup.phonemes.length > 0}
            {#each lookup.phonemes as ph, i (i)}
              <span class="ph" class:vowel={isVowel(ph)}>{ph}</span>
              {#if i < lookup.phonemes.length - 1}
                <button
                  type="button"
                  class="cut-gap"
                  class:on={cuts[i]}
                  aria-pressed={cuts[i]}
                  aria-label={cuts[i]
                    ? `Merge ${ph} and ${lookup.phonemes[i + 1]}`
                    : `Split between ${ph} and ${lookup.phonemes[i + 1]}`}
                  title={cuts[i] ? 'joined here — click to keep them together' : 'click to cut here'}
                  onclick={() => toggleCut(i)}
                >
                  {cuts[i] ? '│' : '·'}
                </button>
              {/if}
            {/each}
          {/if}
        </div>

        {#if lookup}
          <div class="pron">
            <div class="from">
              {#if lookup.pron}
                Said as <b>{lookup.pron.value}</b> — your pronunciation, for {lookup.pron.scope === 'voice' ? 'this voice' : 'every voice'}.
              {:else if lookup.known}
                Its sounds come from the dictionary. Type below to say it differently.
              {:else if lookup.phonemes.length > 0}
                Nothing knows this word: those sounds are a guess. Type below to say how it goes.
              {:else}
                No pronunciation at all yet. Type below to say how it goes.
              {/if}
            </div>
            <div class="row">
              <input
                bind:value={pronInput}
                oninput={onPronInput}
                onkeydown={(e) => {
                  if (e.key === 'Enter') {
                    e.preventDefault();
                    void savePronunciation();
                  }
                }}
                spellcheck="false"
                style="flex:1"
                placeholder="sounds like: mick nug   or ARPAbet: M IH K N AH G"
              />
              <select
                bind:value={pronScope}
                title="every voice: one entry for everyone who says the word. this voice: only this corpus, winning over the shared one."
              >
                <option value="all">every voice</option>
                <option value="voice">this voice only</option>
              </select>
              <button
                type="button"
                disabled={!$can('corpus.edit') || !pronInput.trim() || pronSaving}
                onclick={savePronunciation}
              >
                {pronSaving ? 'saving…' : 'use this'}
              </button>
              {#if lookup.pron}
                <button
                  type="button"
                  disabled={!$can('corpus.edit') || pronSaving}
                  onclick={clearPronunciation}
                >
                  back to the dictionary
                </button>
              {/if}
            </div>
            <div class="pron-preview" class:err={Boolean(pronPreviewError)}>
              {#if pronPreviewError}
                {pronPreviewError}
              {:else if pronPreviewSkipped}
                <span class="meta">never built: this word is skipped</span>
              {:else if pronPreviewPhones && pronPreviewPhones.length > 0}
                {#each pronPreviewPhones as ph, i (i)}
                  <span class="ph sm-ph" class:vowel={isVowel(ph)}>{ph}</span>
                {/each}
                {#if pronPreviewGuessed}
                  <span class="meta">guessed from the spelling; saved as these sounds</span>
                {/if}
              {/if}
            </div>
            <div class="hint">
              Write words that already sound right (<b>mick nug</b>), a lone consonant for its sound (<b>zoo p</b>), ARPAbet if you know it,
              <b>=letters</b> to spell it out, or <b>=skip</b> to never build it.
            </div>
          </div>
        {/if}

        <div class="hint">
          Click the gaps between sounds to move the cuts. Each piece is then taken from one word, whole or trimmed.
          Every candidate clip can be heard before you choose it, and each piece shows its clip's waveform: drag the yellow edges to move exactly where it is cut, click anywhere on it to hear from there, <b>Space</b> to hear the cut again.
        </div>
      </div>

      {#if lookup && lookup.phonemes.length > 0}
        <div class="panel">
          <h2>Pieces</h2>
          <div class="row meta" style="align-items:center;gap:.75rem">
            <span>waveform loudness</span>
            <input
              type="range"
              min="1"
              max="40"
              step="0.5"
              bind:value={gain}
              style="flex:1;max-width:14rem;--p:{((gain - 1) / 39) * 100}%"
            />
            <span class="gain-val">{gain.toFixed(1)}x</span>
            <label class="toggle">
              <input type="checkbox" bind:checked={spectrogram} />
              spectrogram
            </label>
          </div>

          <audio bind:this={srcAudioEl} preload="metadata" hidden></audio>

          <div class="pieces">
            {#each pieces as piece (piece.id)}
              {@const chosen = piece.sourcesList.find((s) => s.word === piece.sourceWord) ?? null}
              {@const clipRows: SpliceSourceClip[] = [{ id: null, duration: null }, ...(chosen?.clip_list ?? [])]}
              {@const cut = cutOf(piece)}
              {@const byHand = piece.manualStart !== null && piece.manualEnd !== null}
              <div class="piece" class:bad={piece.sourcesStatus === 'ready' && piece.sourcesList.length === 0}>
                <div class="g-phones">{piece.phones.join('-')}</div>

                {#if piece.sourcesStatus === 'loading'}
                  <div class="why">looking…</div>
                {:else if piece.sourcesStatus === 'error'}
                  <div class="why err">{piece.sourcesError}</div>
                {:else if piece.sourcesList.length === 0}
                  <div class="why">
                    Nothing in this corpus makes these sounds together. Cut them apart, or the word cannot be built this way.
                  </div>
                {:else}
                  <div class="row" style="margin-bottom:.35rem">
                    <select
                      class="cand-select"
                      value={piece.sourceWord}
                      onchange={(e) => chooseSourceWord(piece, e.currentTarget.value)}
                      aria-label={`Source word for ${piece.phones.join('-')}`}
                    >
                      {#each piece.sourcesList as s (s.word)}
                        {@const cutLabel = s.cuts === 0 ? 'whole word' : s.cuts === 1 ? 'one cut' : 'two cuts'}
                        <option value={s.word}>
                          {s.word} — {cutLabel}, {s.clips} clip{s.clips === 1 ? '' : 's'}{s.after_vowel ? ', cuts after a vowel' : ''}
                        </option>
                      {/each}
                    </select>
                    <button
                      type="button"
                      class="sm"
                      disabled={!piece.where || !cut}
                      title="hear this piece as it is cut now"
                      onclick={() => {
                        if (piece.where && cut) {
                          lastPieceId = piece.id;
                          playRawSpan(piece.where.source_id, cut[0], cut[1], piece.id);
                        }
                      }}
                    >
                      ▶
                    </button>
                  </div>

                  <div class="clips">
                    {#each clipRows as c, ci (c.id ?? `any-${ci}`)}
                      {@const down = hasNegativeRating(c.ratings)}
                      <div
                        role="button"
                        tabindex="0"
                        class="clip"
                        class:on={piece.clip_id === c.id}
                        class:down
                        aria-label={c.id === null ? 'Let the splicer choose a clip' : `Choose clip ${c.id}`}
                        onclick={() => chooseClipId(piece, c.id)}
                        onkeydown={(ev) => {
                          if (ev.target === ev.currentTarget && (ev.key === 'Enter' || ev.key === ' ')) {
                            ev.preventDefault();
                            chooseClipId(piece, c.id);
                          }
                        }}
                      >
                        <span class="id">{c.id === null ? 'any clip — let the splicer choose' : `#${c.id}`}</span>
                        <span class="dur">{c.duration !== null && c.duration !== undefined ? `${Math.round(c.duration * 1000)}ms` : ''}</span>
                        <button
                          type="button"
                          title="hear this clip cut to these sounds"
                          aria-label={c.id === null ? 'Hear the automatically chosen cut' : `Hear cut from clip ${c.id}`}
                          onclick={(ev) => {
                            ev.stopPropagation();
                            void auditionClipOption(piece, c.id);
                          }}
                        >
                          ▶
                        </button>
                      </div>
                    {/each}
                  </div>

                  {#if chosen}
                    <div class="why">
                      {chosen.word} is <b>{chosen.phones.join('-')}</b>; this takes {chosen.cuts === 0 ? 'all of it' : `the ${piece.phones.join('-')} out of it`}.
                      {chosen.clips} clip{chosen.clips === 1 ? '' : 's'} to choose from, longest {Math.round(chosen.longest * 1000)}ms.
                    </div>
                  {/if}

                  <div class="trim">
                    <canvas
                      bind:this={canvasRefs[piece.id]}
                      onpointerdown={(e) => onCanvasPointerDown(e, piece)}
                      onpointermove={(e) => onCanvasPointerMove(e, piece)}
                      onpointerup={(e) => onCanvasPointerUp(e, piece)}
                      onpointercancel={(e) => onCanvasPointerUp(e, piece)}
                      onpointerleave={() => onCanvasPointerLeave(piece)}
                    ></canvas>
                    <div class="trim-bar">
                      <button
                        type="button"
                        disabled={!piece.where || !cut}
                        title="hear the cut, straight from the video (space)"
                        onclick={() => {
                          if (piece.where && cut) {
                            lastPieceId = piece.id;
                            playRawSpan(piece.where.source_id, cut[0], cut[1], piece.id);
                          }
                        }}
                      >
                        ▶ the raw cut
                      </button>
                      <span class="t">
                        {#if piece.whereStatus === 'loading'}
                          finding the cut…
                        {:else if piece.whereStatus === 'error'}
                          <span class="err">{piece.whereError}</span>
                        {:else if piece.wfStatus === 'loading'}
                          loading waveform…
                        {:else if piece.wfStatus === 'error'}
                          <span class="err">{piece.wfError}</span>
                        {:else if piece.where && cut}
                          {Math.round((cut[1] - cut[0]) * 1000)} ms, {fmt(cut[0])} → {fmt(cut[1])} from #{piece.where.clip_id}
                          {byHand ? ' · cut by hand' : ' · the automatic cut'}
                          {#if piece.where.fell_back && !byHand}
                            <span class="warn-num"> · could not cut it, so this is the whole word</span>
                          {/if}
                        {/if}
                      </span>
                      {#if byHand}
                        <button type="button" onclick={() => resetAutomaticCut(piece)}>back to the automatic cut</button>
                      {/if}
                    </div>
                  </div>
                {/if}
              </div>
            {/each}
          </div>

          <div class="row" style="margin-top:.8rem">
            <button
              type="button"
              class="primary"
              disabled={!corpusName || !allPiecesReady || previewing}
              onclick={hearAll}
            >
              {previewing ? 'cutting…' : '▶ hear it'}
            </button>
            <button
              type="button"
              disabled={!canSaveRecipe || saving}
              title={!$can('corpus.edit')
                ? 'Requires corpus.edit permission'
                : !canSaveRecipe
                  ? 'Look up a word and ensure every piece has a source'
                  : 'Save these pieces as the recipe for this word'}
              onclick={saveCurrentRecipe}
            >
              {saving ? 'saving…' : 'save as the recipe for this word'}
            </button>
            <button
              type="button"
              class="danger"
              disabled={!canForgetRecipe || deleting}
              title={!$can('corpus.edit')
                ? 'Requires corpus.edit permission'
                : !savedRecipeExists
                  ? 'No saved recipe for this word'
                  : 'Delete the saved recipe for this word'}
              onclick={forgetCurrentRecipe}
            >
              {deleting ? 'forgetting…' : 'forget the recipe'}
            </button>
          </div>

          {#if previewMediaUrl}
            {#if previewIsVideo}
              <!-- svelte-ignore a11y_media_has_caption -->
              <video bind:this={previewVideoEl} src={previewMediaUrl} controls class="preview-vid"></video>
            {:else}
              <audio src={previewMediaUrl} controls autoplay class="preview-aud"></audio>
            {/if}
          {/if}

          <div
            class="status"
            class:ok={statusKind === 'ok'}
            class:err={statusKind === 'err'}
            class:warn={statusKind === 'warn'}
            role="status"
          >
            {status}
          </div>
          <div class="hint">
            Saving writes the pieces down against this corpus, and every future generation of the word uses them instead of searching.
            The search is good at most words and blind to the ones it gets wrong, which is what this is for.
          </div>
        </div>
      {:else if status}
        <div
          class="panel status"
          class:ok={statusKind === 'ok'}
          class:err={statusKind === 'err'}
          class:warn={statusKind === 'warn'}
          role="status"
        >
          {status}
        </div>
      {/if}
    </div>

    <div>
      <div class="panel">
        <h2>What the splicer does now</h2>
        {#if !lookup}
          <div class="meta">—</div>
        {:else if lookup.auto_segments.length === 0}
          <div class="meta">
            {lookup.phonemes.length > 0 ? 'Nothing in this corpus can build it.' : '—'}
          </div>
        {:else}
          <div class="auto-list">
            {#each lookup.auto_segments as seg, i (i)}
              <div class="auto-seg">
                <div class="auto-top">
                  {#if seg.phones && seg.phones.length > 0}
                    <b>{seg.phones.join('-')}</b>
                    <span class="meta">from</span>
                  {/if}
                  <b>{seg.word}</b>
                  <span class="meta">
                    {seg.cut ? 'trimmed' : 'whole'}, {Math.round((seg.end_time - seg.start_time) * 1000)}ms
                  </span>
                </div>
                {#if seg.approx}
                  <div class="auto-tags"><span class="tag warn">approx</span></div>
                {/if}
              </div>
            {/each}
          </div>
        {/if}
        <div class="row" style="margin-top:.6rem">
          <button
            type="button"
            disabled={!lookup || lookup.auto_segments.length === 0}
            onclick={loadAutoSegments}
          >
            load it into the pieces
          </button>
        </div>
      </div>

      <div class="panel">
        <h2>Saved recipes</h2>
        {#if !corpusName}
          <div class="meta">—</div>
        {:else if recipesLoading}
          <div class="meta">Loading recipes…</div>
        {:else if recipesError}
          <div class="err">{recipesError}</div>
        {:else if recipes.length === 0}
          <div class="meta">None yet. Every word is searched for.</div>
        {:else}
          <div class="recipe-list">
            {#each recipes as r (r.word)}
              {@const rGroups = Array.isArray(r.groups) ? r.groups : []}
              <button
                type="button"
                class="recipe-btn"
                class:current={!!lookup && r.word.toLowerCase() === lookup.word.toLowerCase()}
                onclick={() => pickRecipe(r)}
              >
                <b>{r.word}</b>
                <span class="meta recipe-summary">
                  {rGroups
                    .map((g) => {
                      const phones = Array.isArray(g?.phones) ? g.phones.join('-') : '?';
                      const from = Array.isArray(g?.from) ? (g.from[0] ?? '?') : '?';
                      return `${phones}<${from}`;
                    })
                    .join('  ')}
                </span>
              </button>
            {/each}
          </div>
        {/if}
      </div>
    </div>
  </div>
</div>

<style>
  .page { width: min(1240px, 100% - 2rem); margin: 1.25rem auto 3rem; font-size: 13px; }
  .layout { display: grid; grid-template-columns: minmax(0, 1fr) 22rem; gap: 1rem; align-items: start; }
  @media (max-width: 900px) { .layout { grid-template-columns: minmax(0, 1fr); } }
  .panel { margin-bottom: 1rem; }
  .diag-btn { padding: .28rem .65rem; font-size: .75rem; border-radius: 7px; color: var(--text); margin-left: .75rem; }
  .diag-btn.active { border-color: var(--yellow); color: var(--yellow); }
  .diag-head { display: flex; align-items: center; justify-content: space-between; margin-bottom: .75rem; gap: .5rem; }
  .diag-head h2 { margin: 0; font-size: .75rem; letter-spacing: 1px; color: var(--yellow); font-weight: 600; }
  .diag-actions { display: flex; gap: .4rem; }
  .diag-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(8.5rem, 1fr)); gap: .5rem; margin-bottom: .75rem; }
  .diag-stat {
    background: var(--raised); border: 1px solid var(--line); border-radius: 8px;
    padding: .45rem .6rem; display: flex; flex-direction: column; gap: .15rem;
  }
  .diag-stat .k { font-size: .68rem; color: var(--dim); text-transform: uppercase; letter-spacing: .5px; }
  .diag-stat b { font-size: .95rem; font-weight: 600; }
  .diag-stat.bad-stat { border-color: #5a1f1f; }
  .diag-stat.warn-stat { border-color: #5a4210; }
  .bad-num { color: var(--red); }
  .warn-num { color: var(--amber); }
  .good-num { color: var(--green); }
  .diag-details { max-height: 45vh; overflow-y: auto; display: flex; flex-direction: column; gap: .8rem; font-size: .78rem; }
  .diag-sec h4 { margin: 0 0 .35rem; font-size: .78rem; font-weight: 600; }
  .diag-list { margin: 0; padding-left: 1.2rem; color: var(--muted); }
  .diag-table { width: 100%; border-collapse: collapse; font-size: .74rem; }
  .diag-table th { color: var(--muted); text-align: left; padding: .2rem .4rem; font-weight: 500; }
  .diag-table td { border-top: 1px solid var(--line); padding: .2rem .4rem; }
  .chip-wrap { display: flex; flex-wrap: wrap; gap: .3rem; }
  .nopron-chip {
    background: var(--raised); border: 1px dashed #5a4210; color: var(--amber);
    border-radius: 7px; padding: .18rem .45rem; font-size: .74rem;
  }

  .sm { padding: .2rem .6rem; font-size: .72rem; }
  .row { display: flex; gap: .45rem; align-items: center; margin-bottom: .55rem; flex-wrap: wrap; }
  .word { font-size: 1.05rem; padding: .5rem .75rem; }
  .meta { color: var(--muted); line-height: 1.7; }
  .summary b { color: var(--text); font-weight: 500; }
  .hint { margin-top: .5rem; }
  .gain-val { min-width: 3rem; font-size: .75rem; }
  .toggle { display: inline-flex; align-items: center; gap: .35rem; cursor: pointer; font-size: .75rem; color: var(--text); }

  .phones { display: flex; align-items: stretch; flex-wrap: wrap; gap: 0; margin: .6rem 0 .9rem; min-height: 1.8rem; }
  .ph {
    display: inline-flex; align-items: center; padding: .35rem .6rem;
    background: var(--raised); border: 1px solid var(--line-2); border-radius: 8px;
    font-weight: 700; letter-spacing: .04em; font-size: .92rem; color: var(--text);
  }
  .ph.vowel { color: var(--blue); border-color: #164560; }
  .ph.sm-ph { font-size: .8rem; padding: .2rem .45rem; border-radius: 6px; }
  .cut-gap {
    width: 1.5rem; border: none; background: none; color: var(--line-2);
    font-size: 1.15rem; line-height: 1; padding: 0; border-radius: 6px;
    transition: color .15s, transform .12s;
  }
  .cut-gap:hover { color: var(--muted); transform: scaleY(1.15); }
  .cut-gap.on { color: var(--yellow); font-weight: 700; }

  .pron { border-top: 1px dashed var(--line); margin-top: .2rem; padding-top: .7rem; }
  .pron .from { color: var(--muted); margin-bottom: .45rem; font-size: .78rem; }
  .pron .from b { color: var(--text); font-weight: 500; }
  .pron-preview { display: flex; gap: .3rem; flex-wrap: wrap; align-items: center; min-height: 1.9rem; }
  .pron-preview.err { color: var(--red); }

  .pieces { display: flex; flex-direction: column; gap: .65rem; margin-top: .5rem; }
  .piece {
    background: #101012; border: 1px solid var(--line); border-radius: 10px;
    padding: .7rem; display: flex; flex-direction: column; gap: .4rem;
  }
  .piece.bad { border-color: #5a1f1f; }
  .g-phones { color: var(--yellow); font-weight: 700; }
  .cand-select { flex: 1; min-width: 11rem; max-width: 100%; }
  .why { color: var(--dim); font-size: .72rem; }
  .why b { color: var(--text); font-weight: 500; }

  .clips { max-height: 10rem; overflow-y: auto; border: 1px solid var(--line); border-radius: 8px; }
  .clip {
    display: flex; gap: .45rem; align-items: center; padding: .25rem .45rem;
    cursor: pointer; font-size: .74rem; transition: background .12s;
  }
  .clip:hover { background: var(--raised); }
  .clip.on { background: rgba(255, 229, 0, .08); color: var(--yellow); }
  .clip .id { flex: 1; }
  .clip .dur { color: var(--dim); }
  .clip.down .id { color: #ff9a9a; }
  .clip button { padding: .05rem .4rem; font-size: .7rem; border-radius: 6px; }

  .trim { margin-top: .25rem; }
  .trim canvas {
    width: 100%; height: 88px; display: block; background: #0b0b0c;
    border: 1px solid var(--line); border-radius: 8px; touch-action: none; user-select: none;
  }
  .trim-bar {
    display: flex; gap: .45rem; align-items: center; margin-top: .35rem;
    font-size: .72rem; color: var(--dim); flex-wrap: wrap;
  }
  .trim-bar .t { flex: 1; }
  .trim-bar button { padding: .12rem .45rem; font-size: .72rem; }

  .preview-vid { width: 100%; max-height: 32vh; background: #000; border-radius: 8px; display: block; margin-top: .6rem; }
  .preview-aud { width: 100%; margin-top: .6rem; }

  .auto-list { display: flex; flex-direction: column; gap: .45rem; }
  .auto-seg {
    background: var(--raised); border: 1px solid var(--line); border-radius: 8px;
    padding: .4rem .55rem; display: flex; flex-direction: column; gap: .2rem;
  }
  .auto-top { display: flex; align-items: baseline; gap: .35rem; flex-wrap: wrap; font-size: .78rem; }
  .auto-tags { display: flex; flex-wrap: wrap; }

  .recipe-list { display: flex; flex-direction: column; gap: .35rem; max-height: 22rem; overflow-y: auto; }
  .recipe-btn {
    width: 100%; justify-content: space-between; text-align: left; gap: .5rem;
    padding: .4rem .6rem; font-size: .76rem;
  }
  .recipe-btn.current { border-color: var(--yellow); color: var(--yellow); }
  .recipe-summary { font-size: .7rem; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

  .status { margin-top: .6rem; min-height: 1.2em; color: var(--muted); }
  .status.ok { color: var(--green); }
  .status.err { color: var(--red); }
  .status.warn { color: var(--amber); }
</style>
