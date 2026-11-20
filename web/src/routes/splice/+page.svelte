<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import { api, errorText } from '#lib/api.ts';
  import { can } from '#lib/auth.ts';
  import TopBar from '#lib/components/TopBar.svelte';
  import VoiceSelect from '#lib/components/VoiceSelect.svelte';
  import type {
    CorpusDiagnostics,
    CorpusWaveform,
    SpliceCandidate,
    SpliceLookup,
    SpliceRecipe,
    SpliceRecipeGroup
  } from '#lib/types.ts';
  import { corpora, selectedVoice } from '#lib/voice.ts';

  type LookupMode = 'strict' | 'loose' | 'desperate';

  interface Piece {
    id: number;
    phones: string[];
    clip_id: number | null;
    source_id: number | null;
    word: string;
    start: number;
    end: number;
    winStart: number;
    winDuration: number;
  }

  interface WaveformEntry {
    status: 'loading' | 'ready' | 'error';
    data?: CorpusWaveform;
    error?: string;
  }

  interface DragState {
    pieceId: number;
    edge: 'start' | 'end';
    rectLeft: number;
    rectWidth: number;
    winStart: number;
    winDuration: number;
  }

  const current = $derived($corpora.find((c) => c.name === $selectedVoice) ?? $corpora[0]);
  const corpusName = $derived(current?.name ?? '');

  let word = $state('');
  let mode = $state<LookupMode>('strict');
  let gain = $state(2);
  let status = $state('');
  let statusKind = $state<'ok' | 'err' | 'warn' | ''>('');

  let showDiag = $state(false);
  let diag = $state<CorpusDiagnostics | null>(null);
  let diagLoading = $state(false);
  let diagError = $state('');

  let recipes = $state<SpliceRecipe[]>([]);
  let recipesLoading = $state(false);
  let recipesError = $state('');

  let lookup = $state<SpliceLookup | null>(null);
  let lookupLoading = $state(false);
  let cuts = $state<boolean[]>([]);
  let pieces = $state<Piece[]>([]);
  let savedRecipeLoaded = $state(false);
  let saving = $state(false);
  let deleting = $state(false);
  let playingKey = $state<string | null>(null);

  let waveforms = $state<Record<string, WaveformEntry>>({});
  let dragState = $state<DragState | null>(null);

  let nextPieceId = 1;
  let recipesSeq = 0;
  let diagSeq = 0;
  let lookupSeq = 0;

  let audioEl: HTMLAudioElement | null = null;
  let audioUrl: string | null = null;
  let audioAbort: AbortController | null = null;
  const wfControllers = new Map<string, AbortController>();

  function clamp(v: number, lo: number, hi: number): number {
    return Math.min(hi, Math.max(lo, v));
  }

  function round3(v: number): number {
    return Math.round(v * 1000) / 1000;
  }

  function windowForSpan(start: number, end: number): { winStart: number; winDuration: number } {
    const safeStart = Number.isFinite(start) && start >= 0 ? start : 0;
    const safeEnd = Number.isFinite(end) && end > safeStart ? end : safeStart + 0.25;
    const winStart = Math.max(0, round3(safeStart - 0.25));
    const winDuration = clamp(round3(safeEnd + 0.25 - winStart), 0.5, 60);
    return { winStart, winDuration };
  }

  function makePiece(
    phones: string[],
    clip_id: number | null,
    source_id: number | null,
    pieceWord: string,
    start: number,
    end: number,
    id = nextPieceId++
  ): Piece {
    const { winStart, winDuration } = windowForSpan(start, end);
    return {
      id,
      phones: [...phones],
      clip_id,
      source_id,
      word: pieceWord,
      start,
      end,
      winStart,
      winDuration
    };
  }

  function isPieceValid(p: Piece): p is Piece & { clip_id: number } {
    return (
      p.clip_id !== null &&
      Number.isFinite(p.start) &&
      Number.isFinite(p.end) &&
      p.start >= 0 &&
      p.start < p.end
    );
  }

  function stopAudio(): void {
    audioAbort?.abort();
    audioAbort = null;
    if (audioEl) {
      audioEl.onended = null;
      audioEl.onerror = null;
      audioEl.pause();
      audioEl.removeAttribute('src');
      audioEl.load();
    }
    if (audioUrl) {
      URL.revokeObjectURL(audioUrl);
      audioUrl = null;
    }
    playingKey = null;
  }

  function abortWaveforms(): void {
    for (const ctrl of wfControllers.values()) ctrl.abort();
    wfControllers.clear();
  }

  async function playSegments(
    segments: { clip_id: number; start: number; end: number }[],
    key: string
  ): Promise<void> {
    if (!corpusName || segments.length === 0) return;
    stopAudio();
    const ctrl = new AbortController();
    audioAbort = ctrl;
    playingKey = key;
    try {
      const blob = await api.corpora.splicePreview(corpusName, segments, ctrl.signal);
      if (ctrl.signal.aborted) return;
      if (audioUrl) URL.revokeObjectURL(audioUrl);
      audioUrl = URL.createObjectURL(blob);
      audioEl ??= new Audio();
      audioEl.src = audioUrl;
      audioEl.onended = () => {
        if (playingKey === key) playingKey = null;
      };
      audioEl.onerror = () => {
        if (playingKey === key) playingKey = null;
      };
      await audioEl.play();
    } catch (e) {
      if (e instanceof DOMException && e.name === 'AbortError') return;
      playingKey = null;
      status = errorText(e);
      statusKind = 'err';
    }
  }

  function candidatesForPhones(lk: SpliceLookup, phones: string[]): SpliceCandidate[] {
    const seen = new Set<number>();
    const out: SpliceCandidate[] = [];
    for (const ph of phones) {
      for (const c of lk.candidates[ph] ?? []) {
        if (!seen.has(c.clip_id)) {
          seen.add(c.clip_id);
          out.push(c);
        }
      }
    }
    return out;
  }

  function allLookupCandidates(lk: SpliceLookup): SpliceCandidate[] {
    const seen = new Set<number>();
    const out: SpliceCandidate[] = [];
    for (const list of Object.values(lk.candidates)) {
      for (const c of list) {
        if (!seen.has(c.clip_id)) {
          seen.add(c.clip_id);
          out.push(c);
        }
      }
    }
    return out;
  }

  function groupPhones(phonemes: string[], cutFlags: boolean[]): { offset: number; phones: string[] }[] {
    if (phonemes.length === 0) return [];
    const groups: { offset: number; phones: string[] }[] = [];
    let startIdx = 0;
    for (let i = 0; i < phonemes.length; i++) {
      if (i === phonemes.length - 1 || cutFlags[i]) {
        groups.push({ offset: startIdx, phones: phonemes.slice(startIdx, i + 1) });
        startIdx = i + 1;
      }
    }
    return groups;
  }

  function buildPiecesFromCuts(lk: SpliceLookup, cutFlags: boolean[], prevPieces: Piece[]): Piece[] {
    const prevBySpan = new Map<string, Piece>();
    let prevOffset = 0;
    for (const p of prevPieces) {
      prevBySpan.set(`${prevOffset}:${p.phones.join('\0')}`, p);
      prevOffset += p.phones.length;
    }

    return groupPhones(lk.phonemes, cutFlags).map(({ offset, phones }) => {
      const existing = prevBySpan.get(`${offset}:${phones.join('\0')}`);
      if (existing) {
        return { ...existing, phones: [...phones] };
      }
      const top = lk.candidates[phones[0]]?.[0] ?? candidatesForPhones(lk, phones)[0];
      if (top) {
        return makePiece(phones, top.clip_id, top.source_id, top.word, top.start_time, top.end_time);
      }
      return makePiece(phones, null, null, '', 0, 0);
    });
  }

  function cutsFromGroups(phonemes: string[], groups: { phones: string[] }[]): boolean[] {
    const next = new Array<boolean>(Math.max(0, phonemes.length - 1)).fill(false);
    let offset = 0;
    for (let i = 0; i < groups.length - 1; i++) {
      offset += groups[i].phones.length;
      if (offset > 0 && offset < phonemes.length) {
        next[offset - 1] = true;
      }
    }
    return next;
  }

  function applyRecipeGroups(lk: SpliceLookup, groups: SpliceRecipeGroup[]): void {
    const allCands = allLookupCandidates(lk);
    pieces = groups.map((g) => {
      const cands = candidatesForPhones(lk, g.phones);
      if (g.clip_id != null) {
        const matched =
          cands.find((c) => c.clip_id === g.clip_id) ??
          allCands.find((c) => c.clip_id === g.clip_id);
        return makePiece(
          g.phones,
          g.clip_id,
          matched?.source_id ?? null,
          g.from[0] ?? matched?.word ?? '',
          g.start ?? matched?.start_time ?? 0,
          g.end ?? matched?.end_time ?? 0
        );
      }
      const matched =
        cands.find((c) => g.from.some((w) => w.toLowerCase() === c.word.toLowerCase())) ??
        cands[0];
      if (matched) {
        return makePiece(
          g.phones,
          matched.clip_id,
          matched.source_id,
          matched.word,
          g.start ?? matched.start_time,
          g.end ?? matched.end_time
        );
      }
      return makePiece(g.phones, null, null, g.from[0] ?? '', g.start ?? 0, g.end ?? 0);
    });
    cuts = cutsFromGroups(lk.phonemes, groups);
  }

  function toggleCut(index: number): void {
    if (!lookup || index < 0 || index >= cuts.length) return;
    const nextCuts = [...cuts];
    nextCuts[index] = !nextCuts[index];
    cuts = nextCuts;
    pieces = buildPiecesFromCuts(lookup, nextCuts, pieces);
    savedRecipeLoaded = false;
  }

  async function loadRecipes(name: string): Promise<void> {
    const seq = ++recipesSeq;
    recipesLoading = true;
    recipesError = '';
    try {
      const list = await api.corpora.recipes(name);
      if (seq !== recipesSeq || name !== corpusName) return;
      recipes = list;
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
    status = `Looking up “${q}”…`;
    statusKind = '';
    try {
      const res = await api.corpora.spliceLookup(activeCorpus, q, mode);
      if (seq !== lookupSeq || activeCorpus !== corpusName) return;
      lookup = res;
      const recipeGroups = res.saved_recipe ?? fallbackGroups ?? null;
      if (recipeGroups && recipeGroups.length > 0) {
        applyRecipeGroups(res, recipeGroups);
        savedRecipeLoaded = res.saved_recipe !== null || !!fallbackGroups;
        status = `Loaded saved recipe for “${res.word}” (${recipeGroups.length} ${recipeGroups.length === 1 ? 'piece' : 'pieces'}).`;
        statusKind = 'ok';
      } else {
        savedRecipeLoaded = false;
        cuts = new Array<boolean>(Math.max(0, res.phonemes.length - 1)).fill(true);
        pieces = buildPiecesFromCuts(res, cuts, []);
        if (res.phonemes.length === 0) {
          status = `No pronunciation found for “${res.word}” in ${res.mode} mode.`;
          statusKind = 'warn';
        } else {
          status = `Found ${res.phonemes.length} phonemes for “${res.word}”.`;
          statusKind = '';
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
    void runLookup(r.word, r.groups);
  }

  function loadAutoSegments(): void {
    if (!lookup || lookup.auto_segments.length === 0) return;
    const segs = lookup.auto_segments;
    const nextPieces: Piece[] = segs.map((seg) => {
      let phones: string[];
      if (seg.phones && seg.phones.length > 0) {
        phones = [...seg.phones];
      } else if (seg.at !== null && seg.at >= 0 && seg.at < lookup!.phonemes.length) {
        phones = [lookup!.phonemes[seg.at]];
      } else if (segs.length === 1 && lookup!.phonemes.length > 0) {
        phones = [...lookup!.phonemes];
      } else {
        phones = [];
      }
      return makePiece(phones, seg.clip_id, seg.source_id, seg.word, seg.start_time, seg.end_time);
    });
    pieces = nextPieces;
    savedRecipeLoaded = false;
    const totalPhones = nextPieces.reduce((sum, p) => sum + p.phones.length, 0);
    if (lookup.phonemes.length > 1 && totalPhones === lookup.phonemes.length) {
      cuts = cutsFromGroups(lookup.phonemes, nextPieces);
    }
    status = `Loaded ${nextPieces.length} auto-splicer ${nextPieces.length === 1 ? 'segment' : 'segments'} into pieces.`;
    statusKind = '';
  }

  function selectCandidate(piece: Piece, rawValue: string, cands: SpliceCandidate[]): void {
    if (!rawValue) {
      piece.clip_id = null;
      piece.source_id = null;
      piece.word = '';
      piece.start = 0;
      piece.end = 0;
      return;
    }
    const id = Number(rawValue);
    const chosen = cands.find((c) => c.clip_id === id);
    if (!chosen) return;
    piece.clip_id = chosen.clip_id;
    piece.source_id = chosen.source_id;
    piece.word = chosen.word;
    piece.start = chosen.start_time;
    piece.end = chosen.end_time;
    const { winStart, winDuration } = windowForSpan(chosen.start_time, chosen.end_time);
    piece.winStart = winStart;
    piece.winDuration = winDuration;
  }

  function syncPieceWindow(piece: Piece): void {
    if (piece.source_id === null || !Number.isFinite(piece.start) || !Number.isFinite(piece.end)) return;
    if (piece.start < piece.winStart || piece.end > piece.winStart + piece.winDuration) {
      const { winStart, winDuration } = windowForSpan(piece.start, piece.end);
      piece.winStart = winStart;
      piece.winDuration = winDuration;
    }
  }

  function waveformKey(name: string, sourceId: number, winStart: number, winDuration: number): string {
    return `${name}:${sourceId}:${winStart.toFixed(3)}:${winDuration.toFixed(3)}`;
  }

  async function ensureWaveform(
    name: string,
    sourceId: number,
    winStart: number,
    winDuration: number,
    key: string
  ): Promise<void> {
    if (wfControllers.has(key)) return;
    const ctrl = new AbortController();
    wfControllers.set(key, ctrl);
    waveforms = { ...waveforms, [key]: { status: 'loading' } };
    try {
      const data = await api.corpora.waveform(
        name,
        { source_id: sourceId, start: winStart, duration: winDuration, buckets: 160 },
        ctrl.signal
      );
      if (ctrl.signal.aborted || name !== corpusName) return;
      waveforms = { ...waveforms, [key]: { status: 'ready', data } };
    } catch (e) {
      if (e instanceof DOMException && e.name === 'AbortError') return;
      if (name !== corpusName) return;
      waveforms = { ...waveforms, [key]: { status: 'error', error: errorText(e) } };
    } finally {
      wfControllers.delete(key);
    }
  }

  function startEdgeDrag(e: PointerEvent, piece: Piece, edge: 'start' | 'end', wfData: CorpusWaveform): void {
    e.stopPropagation();
    e.preventDefault();
    const target = e.currentTarget as HTMLElement;
    const box = target.parentElement;
    if (!box) return;
    const rect = box.getBoundingClientRect();
    target.setPointerCapture(e.pointerId);
    dragState = {
      pieceId: piece.id,
      edge,
      rectLeft: rect.left,
      rectWidth: Math.max(1, rect.width),
      winStart: wfData.start,
      winDuration: wfData.duration
    };
  }

  function moveEdgeDrag(e: PointerEvent, piece: Piece): void {
    if (!dragState || dragState.pieceId !== piece.id) return;
    const ratio = clamp((e.clientX - dragState.rectLeft) / dragState.rectWidth, 0, 1);
    const t = round3(dragState.winStart + ratio * dragState.winDuration);
    if (dragState.edge === 'start') {
      piece.start = Math.max(0, Math.min(t, round3(piece.end - 0.01)));
    } else {
      piece.end = Math.max(round3(piece.start + 0.01), t);
    }
  }

  function endEdgeDrag(e: PointerEvent, piece: Piece): void {
    if (!dragState || dragState.pieceId !== piece.id) return;
    const target = e.currentTarget as HTMLElement;
    if (target.hasPointerCapture(e.pointerId)) {
      target.releasePointerCapture(e.pointerId);
    }
    dragState = null;
  }

  function auditionWaveformAt(e: MouseEvent, piece: Piece, wfData: CorpusWaveform): void {
    if (piece.clip_id === null || !Number.isFinite(piece.end)) return;
    const box = e.currentTarget as HTMLElement;
    const rect = box.getBoundingClientRect();
    const ratio = clamp((e.clientX - rect.left) / Math.max(1, rect.width), 0, 1);
    const clicked = round3(wfData.start + ratio * wfData.duration);
    if (clicked < piece.end - 0.01) {
      void playSegments(
        [{ clip_id: piece.clip_id, start: Math.max(0, clicked), end: piece.end }],
        `piece-${piece.id}`
      );
    }
  }

  const validSegments = $derived(
    pieces.filter(isPieceValid).map((p) => ({ clip_id: p.clip_id, start: p.start, end: p.end }))
  );

  const canSaveRecipe = $derived(
    $can('corpus.edit') &&
      !!corpusName &&
      !!lookup &&
      pieces.length > 0 &&
      pieces.every((p) => p.phones.length > 0 && isPieceValid(p))
  );

  const savedRecipeExists = $derived(
    !!lookup &&
      (lookup.saved_recipe !== null ||
        recipes.some((r) => r.word.toLowerCase() === lookup!.word.toLowerCase()))
  );

  const canForgetRecipe = $derived($can('corpus.edit') && !!corpusName && !!lookup && savedRecipeExists);

  function hearAll(): void {
    if (validSegments.length === 0) return;
    void playSegments(validSegments, 'whole-word');
  }

  async function saveCurrentRecipe(): Promise<void> {
    if (!canSaveRecipe || !lookup || !corpusName || saving) return;
    const targetCorpus = corpusName;
    const targetWord = lookup.word;
    const groups: SpliceRecipeGroup[] = pieces.map((p) => ({
      phones: p.phones,
      from: p.word ? [p.word] : [],
      ...(p.clip_id !== null ? { clip_id: p.clip_id, start: p.start, end: p.end } : {})
    }));
    saving = true;
    status = `Saving recipe for “${targetWord}”…`;
    statusKind = '';
    try {
      await api.corpora.saveRecipe(targetCorpus, targetWord, groups);
      if (targetCorpus !== corpusName) return;
      if (lookup && lookup.word.toLowerCase() === targetWord.toLowerCase()) {
        lookup = { ...lookup, saved_recipe: groups };
      }
      savedRecipeLoaded = true;
      await loadRecipes(targetCorpus);
      status = `Saved recipe for “${targetWord}” (${groups.length} ${groups.length === 1 ? 'piece' : 'pieces'}).`;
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
      status = `Forgot recipe for “${targetWord}”.`;
      statusKind = 'ok';
    } catch (e) {
      if (targetCorpus !== corpusName) return;
      status = errorText(e);
      statusKind = 'err';
    } finally {
      deleting = false;
    }
  }

  // Reset all corpus-scoped state and load saved recipes when active corpus changes.
  $effect(() => {
    const name = corpusName;
    lookupSeq++;
    diagSeq++;
    stopAudio();
    abortWaveforms();
    waveforms = {};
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
    } else {
      recipesSeq++;
      recipesLoading = false;
    }
  });

  // Fetch diagnostics whenever the diagnostics drawer opens or corpus changes while open.
  $effect(() => {
    const name = corpusName;
    if (!showDiag || !name) return;
    void loadDiagnostics(name);
  });

  // Fetch waveform peaks for any piece with a source clip whose window isn't cached yet.
  $effect(() => {
    const name = corpusName;
    if (!name) return;
    for (const p of pieces) {
      if (p.source_id === null || !Number.isFinite(p.winDuration) || p.winDuration <= 0) continue;
      const key = waveformKey(name, p.source_id, p.winStart, p.winDuration);
      const cached = untrack(() => waveforms[key]);
      if (!cached) {
        void ensureWaveform(name, p.source_id, p.winStart, p.winDuration, key);
      }
    }
  });

  onDestroy(() => {
    stopAudio();
    abortWaveforms();
  });
</script>

<svelte:head><title>splice editor · YTP Machine</title></svelte:head>

<TopBar>
  <VoiceSelect title="Which voice to edit." />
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
        <button type="button" class="ghost sm" onclick={() => (showDiag = false)}>✕ Close</button>
      </div>
      {#if !corpusName}
        <p class="meta">No voice selected.</p>
      {:else if diagLoading}
        <p class="meta">Loading diagnostics…</p>
      {:else if diagError}
        <p class="err">{diagError}</p>
      {:else if diag}
        <div class="diag-grid">
          <div class="diag-stat"><span class="k">clips</span><b>{diag.clips.toLocaleString()}</b></div>
          <div class="diag-stat"><span class="k">words</span><b>{diag.words.toLocaleString()}</b></div>
          <div class="diag-stat"><span class="k">noises</span><b>{diag.noises.toLocaleString()}</b></div>
          <div class="diag-stat"><span class="k">sources</span><b>{diag.sources.toLocaleString()}</b></div>
          <div class="diag-stat"><span class="k">edited</span><b>{diag.edited.toLocaleString()}</b></div>
          <div class="diag-stat"><span class="k">recipes</span><b>{diag.recipes.toLocaleString()}</b></div>
          <div class="diag-stat"><span class="k">boundary reports</span><b>{diag.boundary_reports.toLocaleString()}</b></div>
          <div class="diag-stat" class:bad-stat={diag.invalid_clips > 0}>
            <span class="k">invalid clips</span><b>{diag.invalid_clips.toLocaleString()}</b>
          </div>
        </div>
        {#if diag.missing_files.length > 0}
          <div class="diag-missing">
            <div class="tag bad">missing files ({diag.missing_files.length})</div>
            <ul>
              {#each diag.missing_files as file (file)}
                <li><code>{file}</code></li>
              {/each}
            </ul>
          </div>
        {:else}
          <div class="hint"><span class="tag good">all source files present</span></div>
        {/if}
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
        <div class="meta">
          Type a word. You get the sounds it needs, what the splicer currently does with it, and every word in the corpus that could supply each piece.
          {#if savedRecipeLoaded}
            <span class="tag good" style="margin-left:.4rem">saved recipe loaded</span>
          {:else if savedRecipeExists}
            <span class="tag" style="margin-left:.4rem">saved recipe exists</span>
          {/if}
        </div>
        <div class="phones">
          {#if lookup && lookup.phonemes.length > 0}
            {#each lookup.phonemes as ph, i (i)}
              <span class="ph">{ph}</span>
              {#if i < lookup.phonemes.length - 1}
                <button
                  type="button"
                  class="cut-gap"
                  class:on={cuts[i]}
                  aria-pressed={cuts[i]}
                  aria-label={cuts[i]
                    ? `Merge ${ph} and ${lookup.phonemes[i + 1]}`
                    : `Split between ${ph} and ${lookup.phonemes[i + 1]}`}
                  title={cuts[i] ? 'Cut here — click to merge into one piece' : 'Merged — click to split here'}
                  onclick={() => toggleCut(i)}
                >
                  {cuts[i] ? '|' : '·'}
                </button>
              {/if}
            {/each}
          {/if}
        </div>
        <div class="hint">
          Click the gaps between sounds to move the cuts. Each piece is then taken from one word, whole or trimmed.
          Every candidate clip can be heard before you choose it, and each piece shows its clip's waveform: drag the yellow edges to trim or click on the waveform to hear from there.
        </div>
        <div
          class="status"
          class:ok={statusKind === 'ok'}
          class:err={statusKind === 'err'}
          class:warn={statusKind === 'warn'}
          role="status"
        >
          {status}
        </div>
      </div>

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
        </div>

        {#if pieces.length === 0}
          <div class="hint">Look a word up to see its pieces.</div>
        {:else}
          <div class="pieces">
            {#each pieces as piece, idx (piece.id)}
              {@const cands = lookup ? candidatesForPhones(lookup, piece.phones) : []}
              {@const hasSelectedInCands = piece.clip_id !== null && cands.some((c) => c.clip_id === piece.clip_id)}
              {@const valid = isPieceValid(piece)}
              {@const wfKey = piece.source_id !== null ? waveformKey(corpusName, piece.source_id, piece.winStart, piece.winDuration) : ''}
              {@const wf = wfKey ? waveforms[wfKey] : undefined}
              <div class="piece">
                <div class="piece-head">
                  <span class="piece-idx">#{idx + 1}</span>
                  <span class="piece-phones">{piece.phones.length > 0 ? piece.phones.join(' ') : '(unassigned)'}</span>
                  <select
                    class="cand-select"
                    value={piece.clip_id !== null ? String(piece.clip_id) : ''}
                    onchange={(e) => selectCandidate(piece, e.currentTarget.value, cands)}
                    aria-label={`Candidate clip for piece ${idx + 1}`}
                  >
                    <option value="">{cands.length === 0 ? '— no matching clips —' : '— pick a clip —'}</option>
                    {#if piece.clip_id !== null && !hasSelectedInCands}
                      <option value={String(piece.clip_id)}>
                        {piece.word || `clip #${piece.clip_id}`} ({piece.start.toFixed(2)}–{piece.end.toFixed(2)}s)
                      </option>
                    {/if}
                    {#each cands as c (c.clip_id)}
                      <option value={String(c.clip_id)}>
                        {c.word} ({c.start_time.toFixed(2)}–{c.end_time.toFixed(2)}s)
                      </option>
                    {/each}
                  </select>
                  <button
                    type="button"
                    class="sm"
                    disabled={!valid}
                    title={valid ? 'Hear this piece' : 'Choose a clip with 0 <= start < end'}
                    onclick={() => {
                      if (isPieceValid(piece)) {
                        void playSegments(
                          [{ clip_id: piece.clip_id, start: piece.start, end: piece.end }],
                          `piece-${piece.id}`
                        );
                      }
                    }}
                  >
                    {playingKey === `piece-${piece.id}` ? '▶ …' : '▶'}
                  </button>
                </div>

                <div class="piece-times">
                  <label>
                    <span>start</span>
                    <input
                      type="number"
                      step="0.01"
                      min="0"
                      bind:value={piece.start}
                      onchange={() => syncPieceWindow(piece)}
                    />
                  </label>
                  <label>
                    <span>end</span>
                    <input
                      type="number"
                      step="0.01"
                      min="0"
                      bind:value={piece.end}
                      onchange={() => syncPieceWindow(piece)}
                    />
                  </label>
                  <span class="meta span-dur">
                    {Number.isFinite(piece.start) && Number.isFinite(piece.end) && piece.end > piece.start
                      ? `${((piece.end - piece.start) * 1000).toFixed(0)} ms`
                      : 'invalid span'}
                  </span>
                </div>

                {#if piece.source_id !== null}
                  {#if wf?.status === 'ready' && wf.data}
                    {@const wfData = wf.data}
                    {@const startPct = clamp(((piece.start - wfData.start) / wfData.duration) * 100, 0, 100)}
                    {@const endPct = clamp(((piece.end - wfData.start) / wfData.duration) * 100, 0, 100)}
                    <!-- svelte-ignore a11y_click_events_have_key_events -->
                    <!-- svelte-ignore a11y_no_static_element_interactions -->
                    <div
                      class="wf-box"
                      title="Drag yellow edges to trim, or click waveform to hear from there"
                      onclick={(e) => auditionWaveformAt(e, piece, wfData)}
                    >
                      <svg viewBox="0 0 160 40" preserveAspectRatio="none" class="wf-svg">
                        <line x1="0" y1="20" x2="160" y2="20" stroke="#25252a" stroke-width="0.6" />
                        {#if wfData.peaks.length > 0}
                          {@const stepW = 160 / wfData.peaks.length}
                          {#each wfData.peaks as peak, bi (bi)}
                            {@const yTop = clamp(20 - peak[1] * gain * 20, 0, 40)}
                            {@const yBot = clamp(20 - peak[0] * gain * 20, 0, 40)}
                            <rect
                              x={bi * stepW}
                              y={yTop}
                              width={Math.max(0.6, stepW * 0.85)}
                              height={Math.max(1, yBot - yTop)}
                              fill="#8d8d96"
                            />
                          {/each}
                        {/if}
                        <rect
                          x={(startPct / 100) * 160}
                          y="0"
                          width={Math.max(0.5, ((endPct - startPct) / 100) * 160)}
                          height="40"
                          fill="rgba(255, 229, 0, 0.16)"
                        />
                      </svg>
                      <div
                        class="wf-edge"
                        style="left:{startPct}%"
                        title="Drag to adjust start"
                        onpointerdown={(e) => startEdgeDrag(e, piece, 'start', wfData)}
                        onpointermove={(e) => moveEdgeDrag(e, piece)}
                        onpointerup={(e) => endEdgeDrag(e, piece)}
                        onpointercancel={(e) => endEdgeDrag(e, piece)}
                      ></div>
                      <div
                        class="wf-edge"
                        style="left:{endPct}%"
                        title="Drag to adjust end"
                        onpointerdown={(e) => startEdgeDrag(e, piece, 'end', wfData)}
                        onpointermove={(e) => moveEdgeDrag(e, piece)}
                        onpointerup={(e) => endEdgeDrag(e, piece)}
                        onpointercancel={(e) => endEdgeDrag(e, piece)}
                      ></div>
                    </div>
                  {:else if wf?.status === 'error'}
                    <div class="wf-msg meta">waveform unavailable ({wf.error})</div>
                  {:else}
                    <div class="wf-msg meta">loading waveform…</div>
                  {/if}
                {/if}
              </div>
            {/each}
          </div>
        {/if}

        <div class="row" style="margin-top:.8rem">
          <button
            type="button"
            class="primary"
            disabled={!corpusName || validSegments.length === 0}
            onclick={hearAll}
          >
            {playingKey === 'whole-word' ? '▶ playing…' : '▶ hear it'}
          </button>
          <button
            type="button"
            disabled={!canSaveRecipe || saving}
            title={!$can('corpus.edit')
              ? 'Requires corpus.edit permission'
              : !canSaveRecipe
                ? 'Look up a word and ensure every piece has a valid clip and span'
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
        <div class="hint">
          Saving writes the pieces down against this corpus, and every future generation of the word uses them instead of searching.
          The search is good at most words and blind to the ones it gets wrong, which is what this is for.
        </div>
      </div>
    </div>

    <div>
      <div class="panel">
        <h2>What the splicer does now</h2>
        {#if !lookup}
          <div class="meta">—</div>
        {:else if lookup.auto_segments.length === 0}
          <div class="meta">No automatic segments found in {lookup.mode} mode.</div>
        {:else}
          <div class="auto-list">
            {#each lookup.auto_segments as seg, i (i)}
              <div class="auto-seg">
                <div class="auto-top">
                  <b>{seg.word}</b>
                  {#if seg.clip_id !== null}<span class="meta">#{seg.clip_id}</span>{/if}
                  <span class="meta">{seg.start_time.toFixed(3)}–{seg.end_time.toFixed(3)}s</span>
                </div>
                <div class="auto-tags">
                  {#if seg.phones && seg.phones.length > 0}
                    <span class="tag">{seg.phones.join(' ')}</span>
                  {/if}
                  {#if seg.approx}<span class="tag warn">approx</span>{/if}
                  {#if seg.cut}<span class="tag">cut</span>{/if}
                </div>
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
          <div class="meta">No saved recipes yet.</div>
        {:else}
          <div class="recipe-list">
            {#each recipes as r (r.word)}
              <button
                type="button"
                class="recipe-btn"
                class:current={!!lookup && r.word.toLowerCase() === lookup.word.toLowerCase()}
                onclick={() => pickRecipe(r)}
              >
                <span>{r.word}</span>
                <span class="meta">{r.groups.length} {r.groups.length === 1 ? 'group' : 'groups'}</span>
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
  .diag-head { display: flex; align-items: center; justify-content: space-between; margin-bottom: .75rem; }
  .diag-head h2 { margin: 0; font-size: .75rem; letter-spacing: 1px; color: var(--yellow); font-weight: 600; }
  .diag-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(8.5rem, 1fr)); gap: .5rem; }
  .diag-stat {
    background: var(--raised); border: 1px solid var(--line); border-radius: 8px;
    padding: .45rem .6rem; display: flex; flex-direction: column; gap: .15rem;
  }
  .diag-stat .k { font-size: .68rem; color: var(--dim); text-transform: uppercase; letter-spacing: .5px; }
  .diag-stat b { font-size: .95rem; font-weight: 600; }
  .diag-stat.bad-stat { border-color: #5a1f1f; }
  .diag-stat.bad-stat b { color: var(--red); }
  .diag-missing { margin-top: .75rem; }
  .diag-missing ul { margin-top: .35rem; padding-left: 1.2rem; color: var(--red); font-size: .75rem; }
  .sm { padding: .2rem .6rem; font-size: .72rem; }
  .row { display: flex; gap: .45rem; align-items: center; margin-bottom: .55rem; flex-wrap: wrap; }
  .word { font-size: 1.05rem; padding: .5rem .75rem; }
  .meta { color: var(--muted); line-height: 1.7; }
  .hint { margin-top: .5rem; }
  .gain-val { min-width: 3rem; font-size: .75rem; }

  .phones { display: flex; align-items: center; flex-wrap: wrap; gap: .2rem; margin: .6rem 0 .9rem; min-height: 1.8rem; }
  .ph {
    display: inline-flex; align-items: center; padding: .22rem .5rem;
    background: var(--raised); border: 1px solid var(--line-2); border-radius: 6px;
    font-weight: 600; font-size: .82rem; color: var(--text);
  }
  .cut-gap {
    padding: .18rem .35rem; min-width: 1.35rem; border-radius: 6px;
    background: transparent; border: 1px dashed var(--line-2); color: var(--dim);
    font-size: .78rem; line-height: 1;
  }
  .cut-gap:hover { border-color: var(--yellow); color: var(--yellow); }
  .cut-gap.on {
    background: rgba(255, 229, 0, .14); border-style: solid; border-color: var(--yellow);
    color: var(--yellow); font-weight: 700;
  }

  .pieces { display: flex; flex-direction: column; gap: .65rem; margin-top: .5rem; }
  .piece {
    background: var(--raised); border: 1px solid var(--line); border-radius: 10px;
    padding: .6rem .7rem; display: flex; flex-direction: column; gap: .45rem;
  }
  .piece-head { display: flex; align-items: center; gap: .45rem; flex-wrap: wrap; }
  .piece-idx { color: var(--dim); font-size: .72rem; min-width: 1.6rem; }
  .piece-phones {
    font-weight: 600; color: var(--yellow); background: rgba(255, 229, 0, .08);
    border: 1px solid rgba(255, 229, 0, .25); border-radius: 6px;
    padding: .15rem .45rem; font-size: .78rem;
  }
  .cand-select { flex: 1; min-width: 11rem; }
  .piece-times { display: flex; align-items: center; gap: .6rem; flex-wrap: wrap; }
  .piece-times label { display: inline-flex; align-items: center; gap: .35rem; font-size: .74rem; color: var(--muted); }
  .piece-times input { width: 5.8rem; padding: .24rem .45rem; font-size: .78rem; }
  .span-dur { font-size: .72rem; }

  .wf-box {
    position: relative; height: 40px; width: 100%; cursor: pointer;
    background: #101012; border: 1px solid var(--line); border-radius: 6px; overflow: hidden;
  }
  .wf-svg { display: block; width: 100%; height: 100%; pointer-events: none; }
  .wf-edge {
    position: absolute; top: 0; bottom: 0; width: 8px; transform: translateX(-50%);
    cursor: ew-resize; z-index: 2;
  }
  .wf-edge::after {
    content: ''; position: absolute; top: 0; bottom: 0; left: 50%; width: 2px;
    transform: translateX(-50%); background: var(--yellow);
  }
  .wf-msg { font-size: .72rem; padding: .2rem 0; }

  .auto-list { display: flex; flex-direction: column; gap: .45rem; }
  .auto-seg {
    background: var(--raised); border: 1px solid var(--line); border-radius: 8px;
    padding: .4rem .55rem; display: flex; flex-direction: column; gap: .25rem;
  }
  .auto-top { display: flex; align-items: baseline; gap: .4rem; flex-wrap: wrap; font-size: .78rem; }
  .auto-tags { display: flex; flex-wrap: wrap; }

  .recipe-list { display: flex; flex-direction: column; gap: .35rem; max-height: 22rem; overflow-y: auto; }
  .recipe-btn {
    width: 100%; justify-content: space-between; text-align: left;
    padding: .4rem .6rem; font-size: .78rem;
  }
  .recipe-btn.current { border-color: var(--yellow); color: var(--yellow); }

  .status { margin-top: .6rem; min-height: 1.2em; color: var(--muted); }
  .status.ok { color: var(--green); }
  .status.err { color: var(--red); }
  .status.warn { color: var(--amber); }
</style>
