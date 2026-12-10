<script lang="ts">
  import { onDestroy, tick } from 'svelte';
  import { errorText } from '#lib/api.ts';
  import { corpora } from '#lib/voice.ts';
  import { fetchPreviewMixKeyboard, type KeyboardSegment } from '#lib/ytpmv/extraApi.ts';
  import {
    autoTone,
    effectiveTone,
    instrumentGroups,
    isOnChip,
    serverParts,
    TONE_TEXT,
    toneLabel,
    type Part,
    type Song
  } from '#lib/ytpmv/model.ts';
  import * as player from '#lib/ytpmv/player.ts';

  let {
    open = false,
    song,
    part = $bindable(),
    anchor = null,
    defaultVoice = '',
    chip = '',
    synth = false,
    renderOptions,
    busy = '',
    onclose,
    onvoice,
    onsamplechange,
    ontextinput,
    onedit,
    onplaypattern,
    onstopforbank,
    onstopaudition
  }: {
    open: boolean;
    song: Song;
    part: Part | undefined;
    anchor: HTMLElement | null;
    defaultVoice?: string;
    chip?: string;
    synth?: boolean;
    renderOptions: () => Record<string, unknown>;
    busy?: string;
    onclose: () => void;
    onvoice: (p: Part) => void;
    onsamplechange?: (p: Part) => void;
    ontextinput?: (p: Part) => void;
    onedit?: (editKey: string) => void;
    onplaypattern: (p: Part) => Promise<{ blob: Blob; duration: number } | null>;
    onstopforbank: () => void;
    onstopaudition: () => void;
  } = $props();

  const NOTES = Array.from({ length: 13 }, (_, i) => 60 + i);
  const KEY_NAMES = ['C', 'C♯', 'D', 'D♯', 'E', 'F', 'F♯', 'G', 'G♯', 'A', 'A♯', 'B', 'C'];
  const BLACK_POS: Record<number, number> = { 1: 12.5, 3: 25, 6: 50, 8: 62.5, 10: 75 };

  interface BankEntry {
    key: string;
    buffer: AudioBuffer;
    segments: Map<number, KeyboardSegment>;
    waves: Map<number, number[]>;
    bytes: number;
  }

  let panelEl = $state<HTMLElement>();
  let canvasEl = $state<HTMLCanvasElement>();
  let posLeft = $state(16);
  let posTop = $state(80);
  let waveStatus = $state('Play a key to hear this instrument.');
  let patternStatus = $state('');
  let keyboardState = $state<'idle' | 'loading' | 'ready' | 'error'>('idle');
  let activeNote = $state(60);
  let playingNotes = $state<Set<number>>(new Set());
  let patternActive = $state(false);

  let audioCtx: AudioContext | null = null;
  const banks = new Map<string, BankEntry>();
  let pending: { key: string; abort: AbortController; promise: Promise<BankEntry | null> } | null = null;
  let currentBank: BankEntry | null = null;
  let cacheTimer: ReturnType<typeof setTimeout> | undefined;
  let keyIntent = 0;
  let patternSeq = 0;
  let rafId = 0;
  let peaks: number[] = [];
  let waveClock: { start: number; duration: number } | null = null;
  let patternDuration = 0;

  interface VoiceHandle {
    source: AudioBufferSourceNode;
    note: number;
  }
  const voices = new Set<VoiceHandle>();

  const analysis = $derived(song.analysis);
  const ins = $derived(analysis.instruments);
  const partAnalysis = $derived.by(() => {
    const id = part?.id;
    return id ? analysis.parts.find((p) => p.id === id) : undefined;
  });
  const onChip = $derived(part ? isOnChip(analysis, partAnalysis, part, chip, synth) : false);
  const tone = $derived(part ? effectiveTone(analysis, partAnalysis, part, chip, synth) : 'clean');
  const autoToneName = $derived(part ? autoTone(analysis, partAnalysis, part, chip, synth) : 'clean');
  const groups = $derived(part ? instrumentGroups(analysis, part, chip, synth) : []);
  const showPatch = $derived(
    Boolean(
      part &&
        !part.isDrums &&
        onChip &&
        (['opl2', 'opl3', 'snes'].includes(tone) || (!part.tone && Boolean(partAnalysis?.program_table)))
    )
  );
  const words = $derived.by(() => {
    const u = Object.keys(analysis.units ?? {}).map((x) => `/${x}/`);
    const n = Object.keys(analysis.noises ?? {}).map((x) => `*${x}*`);
    const a = (part?.alternatives ?? []).map((x) => x.text);
    return [...new Set([...a, ...n, ...u])];
  });

  function getAudioContext(): AudioContext {
    if (!audioCtx) {
      const Ctor = window.AudioContext || (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext;
      audioCtx = new Ctor({ latencyHint: 'interactive' });
    }
    return audioCtx;
  }

  function buildKeyboardState(): { key: string; payload: Record<string, unknown> } | null {
    if (!part) return null;
    const allParts = serverParts(song, { chip, synth, defaultVoice, applySolo: false });
    const single = allParts.find((x) => x.id === part.id);
    if (!single) return null;
    const sound = { ...single, mute: false, visible: false };
    const opts = { ...renderOptions() };
    for (const k of ['max_seconds', 'layout', 'media_fit', 'center_tiles', 'tile_order', 'draft', 'flip', 'flash', 'dim', 'labels']) {
      delete opts[k];
    }
    const payload = {
      midi_id: song.midiId,
      part_id: part.id,
      parts: [sound],
      options: opts,
      ...(defaultVoice && !synth ? { voice: defaultVoice } : {})
    };
    return { key: JSON.stringify(payload), payload };
  }

  function computeWaveform(buffer: AudioBuffer, offset: number, duration: number, width: number): number[] {
    const data = buffer.getChannelData(0);
    const start = Math.max(0, Math.round(offset * buffer.sampleRate));
    const end = Math.min(data.length, Math.round((offset + duration) * buffer.sampleRate));
    const hop = Math.max(1, Math.ceil((end - start) / width));
    let maximum = 0;
    const values = Array.from({ length: width }, (_, x) => {
      let peak = 0;
      const a = start + x * hop;
      const b = Math.min(end, a + hop);
      for (let i = a; i < b; i++) peak = Math.max(peak, Math.abs(data[i] ?? 0));
      maximum = Math.max(maximum, peak);
      return peak;
    });
    const norm = Math.max(0.001, maximum);
    return values.map((v) => v / norm);
  }

  function drawCanvas(): void {
    const canvas = canvasEl;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    ctx.clearRect(0, 0, canvas.width, canvas.height);
    ctx.strokeStyle = '#3ddc97';
    ctx.lineWidth = 1;
    ctx.beginPath();
    for (let x = 0; x < canvas.width; x++) {
      const peak = peaks[x] ?? 0;
      ctx.moveTo(x, 60 - peak * 54);
      ctx.lineTo(x, 60 + peak * 54);
    }
    ctx.stroke();

    if (patternActive && patternDuration > 0 && player.isLoaded()) {
      const frac = Math.min(1, Math.max(0, player.getCurrentTime() / patternDuration));
      ctx.fillStyle = '#ffe500';
      ctx.fillRect(frac * canvas.width, 0, 2, canvas.height);
    } else if (waveClock && audioCtx) {
      const frac = Math.min(1, Math.max(0, (audioCtx.currentTime - waveClock.start) / waveClock.duration));
      ctx.fillStyle = '#ffe500';
      ctx.fillRect(frac * canvas.width, 0, 2, canvas.height);
    }
  }

  function animate(): void {
    drawCanvas();
    const shouldContinue = voices.size > 0 || (patternActive && !player.isPaused());
    if (shouldContinue) {
      rafId = requestAnimationFrame(animate);
    } else {
      rafId = 0;
      if (patternActive && player.isPaused() && !player.isLoaded()) {
        patternActive = false;
      }
    }
  }

  function cancelPreparation(): void {
    clearTimeout(cacheTimer);
    cacheTimer = undefined;
    pending?.abort.abort();
    pending = null;
  }

  function syncPlayingNotes(): void {
    playingNotes = new Set([...voices].map((v) => v.note));
  }

  function stopNotes(): void {
    ++keyIntent;
    for (const v of voices) {
      try {
        v.source.stop();
        v.source.disconnect();
      } catch {
        /* ignore already stopped */
      }
    }
    voices.clear();
    syncPlayingNotes();
    waveClock = null;
    patternActive = false;
    cancelAnimationFrame(rafId);
    rafId = 0;
    drawCanvas();
  }

  function showBank(entry: BankEntry): void {
    currentBank = entry;
    keyboardState = 'ready';
    waveStatus = `Keyboard ready · ${entry.segments.size} notes cached in this tab`;
    if (!voices.size && !patternActive) {
      peaks = entry.waves.get(activeNote) ?? [];
      drawCanvas();
    }
  }

  async function ensureBank(): Promise<BankEntry | null> {
    const state = buildKeyboardState();
    if (!state) return null;
    if (banks.has(state.key)) {
      const entry = banks.get(state.key)!;
      banks.delete(state.key);
      banks.set(state.key, entry);
      showBank(entry);
      return entry;
    }
    if (pending?.key === state.key) return pending.promise;

    cancelPreparation();
    currentBank = null;
    keyboardState = 'loading';
    waveStatus = `Preparing keyboard · ${NOTES.length} notes…`;

    const abort = new AbortController();
    const request: { key: string; abort: AbortController; promise: Promise<BankEntry | null> } = {
      key: state.key,
      abort,
      promise: Promise.resolve(null)
    };
    pending = request;

    request.promise = (async () => {
      const { blob, info } = await fetchPreviewMixKeyboard(
        {
          midi_id: song.midiId,
          part_id: part!.id,
          parts: state.payload.parts as Record<string, unknown>[],
          options: state.payload.options as Record<string, unknown>,
          voice: state.payload.voice as string | undefined,
          notes: NOTES,
          seconds: 2
        },
        abort.signal
      );
      if (abort.signal.aborted) throw new DOMException('Keyboard changed', 'AbortError');
      const arrayBuf = await blob.arrayBuffer();
      const buffer = await getAudioContext().decodeAudioData(arrayBuf);
      if (abort.signal.aborted) throw new DOMException('Keyboard changed', 'AbortError');

      const segments = new Map((info.keyboard ?? []).map((s) => [s.note, s]));
      if (
        NOTES.some((n) => !segments.has(n)) ||
        [...segments.values()].some((s) => s.offset < 0 || s.duration <= 0 || s.offset + s.duration > buffer.duration + 0.05)
      ) {
        throw new Error('The keyboard audio bank is incomplete.');
      }
      const width = canvasEl?.width || 900;
      const waves = new Map<number, number[]>();
      for (const [note, seg] of segments) {
        waves.set(note, computeWaveform(buffer, seg.offset, seg.duration, width));
      }
      const entry: BankEntry = {
        key: state.key,
        buffer,
        segments,
        waves,
        bytes: buffer.length * buffer.numberOfChannels * 4
      };
      banks.set(state.key, entry);
      let totalBytes = [...banks.values()].reduce((sum, b) => sum + b.bytes, 0);
      while ((totalBytes > 48 * 1024 * 1024 || banks.size > 6) && banks.size > 1) {
        const oldestKey = banks.keys().next().value;
        if (!oldestKey) break;
        totalBytes -= banks.get(oldestKey)!.bytes;
        banks.delete(oldestKey);
      }
      if (buildKeyboardState()?.key === state.key) showBank(entry);
      return entry;
    })()
      .catch((err) => {
        if (err instanceof DOMException && err.name === 'AbortError') throw err;
        if (pending === request) {
          keyboardState = 'error';
          waveStatus = `Keyboard unavailable: ${errorText(err)} Press a key to retry.`;
        }
        throw err;
      })
      .finally(() => {
        if (pending === request) pending = null;
      });

    return request.promise;
  }

  function scheduleBank(): void {
    const state = buildKeyboardState();
    if (!state) return;
    if (currentBank?.key === state.key || pending?.key === state.key) return;
    currentBank = null;
    cancelPreparation();
    stopNotes();
    keyboardState = 'loading';
    cacheTimer = setTimeout(() => {
      void ensureBank().catch(() => {});
    }, 250);
  }

  async function playNote(note: number): Promise<void> {
    activeNote = note;
    const intent = ++keyIntent;
    const state = buildKeyboardState();
    if (!state) return;
    const ctx = getAudioContext();
    const resumed = ctx.resume();
    try {
      clearTimeout(cacheTimer);
      const entry = await ensureBank();
      await resumed;
      if (!entry || intent !== keyIntent || buildKeyboardState()?.key !== state.key || !open) return;

      if (voices.size === 0) {
        onstopforbank();
        patternActive = false;
      }
      if (intent !== keyIntent || buildKeyboardState()?.key !== state.key) return;
      if (voices.size >= 8) {
        const oldest = voices.values().next().value;
        if (oldest) {
          try {
            oldest.source.stop();
            oldest.source.disconnect();
          } catch {
            /* ignore */
          }
          voices.delete(oldest);
        }
      }
      const segment = entry.segments.get(note);
      if (!segment) return;
      const source = ctx.createBufferSource();
      source.buffer = entry.buffer;
      source.connect(ctx.destination);
      const handle: VoiceHandle = { source, note };
      voices.add(handle);
      syncPlayingNotes();

      source.onended = () => {
        voices.delete(handle);
        try {
          source.disconnect();
        } catch {
          /* ignore */
        }
        syncPlayingNotes();
        if (!voices.size) {
          waveClock = null;
          cancelAnimationFrame(rafId);
          rafId = 0;
          drawCanvas();
        }
      };

      source.start(0, segment.offset, segment.duration);
      peaks = entry.waves.get(note) ?? [];
      waveClock = { start: ctx.currentTime, duration: segment.duration };
      waveStatus = `${KEY_NAMES[note - 60]} · cached instrument · ${entry.segments.size} keys ready`;
      cancelAnimationFrame(rafId);
      animate();
    } catch (err) {
      if (!(err instanceof DOMException && err.name === 'AbortError')) {
        waveStatus = errorText(err);
      }
    }
  }

  async function handlePlayPattern(): Promise<void> {
    if (!part) return;
    cancelPreparation();
    stopNotes();
    const seq = ++patternSeq;
    peaks = [];
    drawCanvas();
    waveStatus = 'Preparing track pattern…';
    patternStatus = '';
    try {
      const res = await onplaypattern(part);
      if (!res || seq !== patternSeq || !open) return;
      patternDuration = Math.max(0.01, res.duration);
      waveStatus = `${res.duration.toFixed(2)}s · isolated instrument audition`;
      const buf = await res.blob.arrayBuffer();
      const audio = await getAudioContext().decodeAudioData(buf);
      if (seq !== patternSeq || !open) return;
      peaks = computeWaveform(audio, 0, audio.duration, canvasEl?.width || 900);
      patternDuration = Math.max(0.01, audio.duration);
      patternActive = true;
      cancelAnimationFrame(rafId);
      animate();
    } catch (err) {
      if (seq === patternSeq) {
        waveStatus = `${errorText(err)} · waveform unavailable`;
      }
    }
  }

  function handleStopAll(): void {
    ++patternSeq;
    stopNotes();
    onstopaudition();
  }

  function positionPopover(): void {
    if (!panelEl) return;
    const w = panelEl.offsetWidth || 540;
    const h = panelEl.offsetHeight || 420;
    const rect = anchor?.getBoundingClientRect();
    const targetX = rect ? rect.right + 8 : window.innerWidth / 2 - w / 2;
    const targetY = rect ? rect.top : 90;
    posLeft = Math.max(8, Math.min(window.innerWidth - w - 8, targetX));
    posTop = Math.max(8, Math.min(window.innerHeight - h - 8, targetY));
  }

  let lastOpenPartKey = '';
  $effect(() => {
    if (!open || !part) {
      ++patternSeq;
      stopNotes();
      cancelPreparation();
      lastOpenPartKey = '';
      return;
    }
    const key = `${song.midiId}:${part.id}`;
    if (key !== lastOpenPartKey) {
      lastOpenPartKey = key;
      peaks = [];
      patternStatus = '';
      waveStatus = 'Play a key to hear this instrument.';
      void tick().then(() => {
        positionPopover();
        drawCanvas();
      });
    }
    // Re-schedule bank whenever sound parameters change while open.
    const state = buildKeyboardState();
    if (state) {
      if (currentBank?.key !== state.key && pending?.key !== state.key) {
        scheduleBank();
      }
    }
  });

  function stepTake(delta: number) {
    if (!part) return;
    const n = Math.max(1, part.takesCount);
    part.take = ((part.take + delta) % n + n) % n;
    onsamplechange?.(part);
    onedit?.(`${part.id}:take`);
    void playNote(activeNote);
  }

  function handleWindowPointerDown(e: PointerEvent) {
    if (!open) return;
    const target = e.target as HTMLElement | null;
    if (!target) return;
    if (panelEl?.contains(target)) return;
    if (target.closest('[data-track-sound]')) return;
    onclose();
  }

  function handleWindowKeyDown(e: KeyboardEvent) {
    if (!open) return;
    if (e.key === 'Escape') {
      e.preventDefault();
      onclose();
    }
  }

  onDestroy(() => {
    cancelPreparation();
    stopNotes();
    void audioCtx?.close().catch(() => {});
  });
</script>

<svelte:window onpointerdown={handleWindowPointerDown} onkeydown={handleWindowKeyDown} />

{#if open && part}
  <div
    bind:this={panelEl}
    class="track-instrument"
    role="dialog"
    tabindex="-1"
    aria-label="Track instrument"
    style:left="{posLeft}px"
    style:top="{posTop}px"
  >
    <header>
      <div>
        <small>TRACK INSTRUMENT</small>
        <h3>
          {part.instrument || part.name} · {onChip
            ? toneLabel(analysis, partAnalysis, part, chip, synth)
            : part.corpus || defaultVoice || 'no voice'}
        </h3>
      </div>
      <button type="button" class="close-btn" onclick={onclose} aria-label="Close instrument">×</button>
    </header>

    <div class="instrument-fields">
      <label>
        Instrument
        <select
          value={part.tone}
          aria-label="Quick instrument"
          onchange={(e) => {
            if (!part) return;
            part.tone = e.currentTarget.value;
            if (isOnChip(analysis, partAnalysis, part, chip, synth) && !part.base.text) {
              part.mute = false;
              part.visible = true;
            }
            onedit?.(`${part.id}:instrument`);
          }}
        >
          <option value="">
            Auto · {chip || synth ? TONE_TEXT[autoToneName] || autoToneName.replace(/-/g, ' ') : 'the voice'}
          </option>
          {#each groups as g (g.label)}
            <optgroup label={g.label}>
              {#each g.tones as [name, about] (name)}
                <option value={name} title={about}>{TONE_TEXT[name] || name.replace(/-/g, ' ')}</option>
              {/each}
            </optgroup>
          {/each}
        </select>
      </label>

      {#if !onChip && !synth}
        <label>
          Voice
          <select
            value={part.corpus}
            onchange={(e) => {
              if (part) {
                part.corpus = e.currentTarget.value;
                onvoice(part);
              }
            }}
            aria-label="Quick voice"
          >
            <option value="">song default{defaultVoice ? ` (${defaultVoice})` : ''}</option>
            {#each $corpora as c (c.name)}<option value={c.name}>{c.name}</option>{/each}
          </select>
        </label>
      {/if}

      {#if showPatch}
        <label>
          Patch
          <select
            value={String(part.program ?? part.base.program ?? 0)}
            aria-label="Quick patch"
            onchange={(e) => {
              if (!part) return;
              part.program = parseInt(e.currentTarget.value, 10);
              onedit?.(`${part.id}:program`);
            }}
          >
            {#each ins.programs as pname, idx (idx)}
              <option value={String(idx)}>{idx === part.base.program ? '• ' : ''}{pname}</option>
            {/each}
          </select>
        </label>
      {/if}
    </div>

    {#if !onChip && !synth}
      <div class="sample-fields">
        <label class="instrument-sample">
          Sample
          <input
            type="text"
            list="ytpmv-popover-words"
            maxlength="60"
            value={part.text}
            aria-label="Quick sample"
            oninput={(e) => {
              if (!part) return;
              part.text = e.currentTarget.value;
              part.take = 0;
              ontextinput?.(part);
              onedit?.(`${part.id}:text`);
            }}
          />
          <datalist id="ytpmv-popover-words">{#each words as w (w)}<option value={w}></option>{/each}</datalist>
        </label>

        <div class="instrument-takes">
          <button type="button" onclick={() => stepTake(-1)} aria-label="Previous instrument take">◀</button>
          <span>take {part.take + 1}/{Math.max(1, part.takesCount)}</span>
          <button type="button" onclick={() => stepTake(1)} aria-label="Next instrument take">▶</button>
        </div>

        {#if part.alternatives.length}
          <div class="instrument-suggestions">
            <small>Suggested sounds</small>
            <div class="alt-list">
              {#each part.alternatives as a (a.text + ':' + a.take)}
                <button
                  type="button"
                  class:on={a.text === part.text && a.take === part.take}
                  onclick={() => {
                    if (!part) return;
                    part.text = a.text;
                    part.take = a.take;
                    onsamplechange?.(part);
                    onedit?.(`${part.id}:alt`);
                    void playNote(activeNote);
                  }}
                >{a.text}</button>
              {/each}
            </div>
          </div>
        {/if}
      </div>
    {/if}

    <canvas bind:this={canvasEl} width="900" height="120" aria-label="Audition audio waveform"></canvas>
    <p class="wave-status" data-state={keyboardState}>{waveStatus}</p>

    <div class="instrument-keyboard" aria-label="Audition keyboard" aria-busy={keyboardState === 'loading'}>
      {#each NOTES as note, i (note)}
        {@const label = KEY_NAMES[i]}
        {@const isBlack = label.includes('♯')}
        <button
          type="button"
          class:black={isBlack}
          class:white={!isBlack}
          class:playing={playingNotes.has(note)}
          style:left={isBlack ? `${BLACK_POS[i] - 3.5}%` : undefined}
          aria-label="Audition {label}{i === 12 ? '5' : '4'}"
          onclick={() => void playNote(note)}
        >{label}{i === 0 ? '4' : i === 12 ? '5' : ''}</button>
      {/each}
    </div>

    <div class="instrument-actions">
      <button type="button" class="play" disabled={busy !== ''} onclick={() => void handlePlayPattern()}>▶ Play track pattern</button>
      <button type="button" onclick={handleStopAll}>■ Stop audition</button>
      <span>Keys audition this instrument alone (up to 8 voices).</span>
    </div>

    {#if patternStatus}
      <div class="hint" role="status">{patternStatus}</div>
    {/if}
  </div>
{/if}

<style>
  .track-instrument {
    position: fixed; z-index: 60; width: min(540px, calc(100vw - 16px)); max-height: calc(100vh - 16px);
    overflow: auto; padding: 1rem; background: var(--surface); color: var(--text);
    border: 1px solid var(--line-2); border-radius: 10px; box-shadow: 0 18px 70px #000b;
  }
  header { display: flex; align-items: flex-start; justify-content: space-between; gap: 1rem; margin-bottom: .8rem; }
  header small { color: var(--green); font-size: .6rem; letter-spacing: .1em; }
  h3 { font-size: .88rem; margin-top: .3rem; font-weight: 500; overflow-wrap: anywhere; }
  .close-btn { min-height: 30px; min-width: 30px; padding: .1rem .45rem; }
  .instrument-fields { display: flex; flex-wrap: wrap; gap: .6rem; }
  .instrument-fields label { flex: 1 1 160px; min-width: 0; }
  label { display: flex; flex-direction: column; gap: .3rem; color: var(--muted); font-size: .68rem; }
  select, input { width: 100%; min-width: 0; font-size: .75rem; }
  .sample-fields { margin-top: .7rem; }
  .instrument-takes { display: flex; align-items: center; gap: .5rem; margin: .45rem 0 .65rem; font-size: .7rem; color: var(--muted); }
  .instrument-takes button { min-height: 28px; padding: .1rem .45rem; }
  .instrument-suggestions small { color: var(--muted); font-size: .65rem; }
  .alt-list { display: flex; flex-wrap: wrap; gap: .35rem; max-height: 110px; overflow: auto; margin: .4rem 0 .7rem; }
  .alt-list button { font-size: .7rem; padding: .2rem .5rem; min-height: 28px; border-radius: 999px; }
  .alt-list button.on { border-color: var(--yellow); color: var(--yellow); }
  canvas { display: block; width: 100%; height: 68px; background: var(--bg); border: 1px solid var(--line); border-radius: 4px; margin-top: .5rem; }
  .wave-status { font-size: .64rem; color: var(--muted); margin: .35rem 0 .65rem; }
  .wave-status[data-state='error'] { color: var(--red); }
  .instrument-keyboard { position: relative; display: flex; gap: 2px; height: 85px; background: var(--bg); padding: 4px; border-radius: 4px; }
  .instrument-keyboard button { min-width: 0; flex: 1; display: flex; justify-content: center; align-items: flex-end; padding: 3px 0; border-radius: 0 0 3px 3px; font-size: .58rem; border: 0; }
  .instrument-keyboard .white { background: #c6c6cd; color: #242428; }
  .instrument-keyboard .black { position: absolute; top: 4px; width: 7%; z-index: 2; background: #29292f; color: #aaa; height: 62%; }
  .instrument-keyboard button:active, .instrument-keyboard button.playing { background: var(--green); color: var(--bg); }
  .instrument-actions { display: flex; flex-wrap: wrap; gap: .4rem; align-items: center; margin-top: .7rem; }
  .instrument-actions button { font-size: .7rem; min-height: 32px; }
  .instrument-actions .play { color: var(--green); }
  .instrument-actions span { font-size: .6rem; color: var(--muted); }
</style>
