<script lang="ts">
  import { onDestroy } from 'svelte';
  import { SvelteMap } from 'svelte/reactivity';
  import { corpora } from '#lib/voice.ts';
  import { fetchMidiNotes } from '#lib/ytpmv/extraApi.ts';
  import {
    isOnChip,
    toneLabel,
    type Part,
    type PartAnalysisExt,
    type Song
  } from '#lib/ytpmv/model.ts';

  let {
    song,
    parts,
    defaultVoice = '',
    chip = '',
    synth = false,
    speed = 1,
    selected = null,
    playhead = $bindable(0),
    playing = false,
    useRange = $bindable(false),
    rangeStart = $bindable(0),
    rangeLength = $bindable(10),
    busyParts = new Set<string>(),
    empty = 'This song has no parts.',
    onselect,
    onflag,
    oncorpuschange,
    onopensound,
    ontoggleplay,
    onseek,
    onclearrange
  }: {
    song: Song;
    parts: Part[];
    defaultVoice?: string;
    chip?: string;
    synth?: boolean;
    speed?: number;
    selected?: string | null;
    playhead?: number;
    playing?: boolean;
    useRange?: boolean;
    rangeStart?: number;
    rangeLength?: number;
    busyParts?: Set<string>;
    empty?: string;
    onselect?: (id: string) => void;
    onflag?: (id: string, flag: 'mute' | 'solo') => void;
    oncorpuschange?: (id: string, corpus: string) => void;
    onopensound?: (id: string, anchor: HTMLElement) => void;
    ontoggleplay?: () => void;
    onseek?: (time: number, keepPlaying: boolean, keepRange?: boolean) => void;
    onclearrange?: () => void;
  } = $props();

  let lanesEl = $state<HTMLDivElement>();
  let rulerEl = $state<HTMLButtonElement>();
  let lanesWidth = $state(800);
  let lanesHeight = $state(420);
  let scrollLeft = $state(0);
  let scrollTop = $state(0);

  let zoom = $state(1);
  let followPlayback = $state(true);
  let noteStatusSuffix = $state('');

  // High-res note cache per part id
  const noteDetails = new SvelteMap<string, [number, number, number][]>();
  const cacheMeta = new Map<string, { start: number; end: number; zoom: number }>();
  let noteTimer: ReturnType<typeof setTimeout> | undefined;
  let noteAbort: AbortController | null = null;
  let noteRequestId = 0;

  let drag: {
    pointerId: number;
    start: number;
    range: boolean;
    wasPlaying: boolean;
    rangeEnd: number;
  } | null = null;

  const clamp = (v: number, a: number, b: number) => Math.max(a, Math.min(b, v));

  function fmtTime(value: number, precise = false): string {
    const units = precise ? 100 : 1;
    const ticks = precise ? Math.round(Math.max(0, value) * units) : Math.floor(Math.max(0, value));
    const m = Math.floor(ticks / (60 * units));
    const s = ((ticks % (60 * units)) / units).toFixed(precise ? 2 : 0).padStart(precise ? 5 : 2, '0');
    return `${m}:${s}`;
  }

  const effectiveSpeed = $derived(Math.max(0.25, speed || 1));
  const duration = $derived(Math.max(0.001, song.duration / effectiveSpeed));
  const headWidth = $derived(lanesWidth <= 650 ? 190 : lanesWidth <= 1050 ? 320 : 360);
  const rowHeight = $derived(lanesWidth <= 650 ? 120 : 86);
  const baseWidth = $derived(Math.max(100, lanesWidth - headWidth));
  const timeWidth = $derived(Math.min(200000, baseWidth * zoom));
  const zoomSliderValue = $derived(Math.log2(zoom) * 10);

  // Virtualization when > 80 tracks
  const virtualized = $derived(parts.length > 80);
  const firstRow = $derived(
    virtualized ? Math.max(0, Math.floor(Math.max(0, scrollTop - 31) / rowHeight) - 4) : 0
  );
  const lastRow = $derived(
    virtualized
      ? Math.min(parts.length, firstRow + Math.ceil((lanesHeight || 480) / rowHeight) + 9)
      : parts.length
  );
  const visibleParts = $derived(parts.slice(firstRow, lastRow));
  const topSpacerPx = $derived(virtualized ? firstRow * rowHeight : 0);
  const bottomSpacerPx = $derived(virtualized ? Math.max(0, parts.length - lastRow) * rowHeight : 0);

  // Ruler ticks & visible span
  const visStart = $derived(clamp((scrollLeft / timeWidth) * duration, 0, duration));
  const visEnd = $derived(
    clamp(((scrollLeft + Math.max(1, lanesWidth - headWidth)) / timeWidth) * duration, 0, duration)
  );
  const tickStep = $derived.by(() => {
    const target = (80 / timeWidth) * duration;
    return [0.1, 0.25, 0.5, 1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 1800, 3600].find((s) => s >= target) ?? 3600;
  });
  const ticks = $derived.by(() => {
    const out: number[] = [];
    const first = Math.ceil(visStart / tickStep) * tickStep;
    const cap = Math.min(duration, visEnd + tickStep);
    for (let t = first; t <= cap; t += tickStep) out.push(t);
    return out;
  });

  const clampedRangeStart = $derived(clamp(rangeStart, 0, duration));
  const clampedRangeEnd = $derived(clamp(rangeStart + rangeLength, clampedRangeStart, duration));
  const cursorLeftPx = $derived(headWidth + (clamp(playhead, 0, duration) / duration) * timeWidth);

  function setZoom(nextZoom: number, anchorX = lanesWidth / 2): void {
    const el = lanesEl;
    const oldTW = timeWidth;
    const anchor = el ? clamp((el.scrollLeft + anchorX - headWidth) / oldTW, 0, 1) : 0;
    const targetZoom = clamp(nextZoom, 1, 128);
    zoom = targetZoom;
    if (targetZoom === 1) {
      noteDetails.clear();
      cacheMeta.clear();
      noteStatusSuffix = '';
    }
    if (el) {
      const nextTW = Math.min(200000, Math.max(100, lanesWidth - headWidth) * targetZoom);
      const nextScroll = Math.max(0, anchor * nextTW - (anchorX - headWidth));
      requestAnimationFrame(() => {
        if (lanesEl) {
          lanesEl.scrollLeft = nextScroll;
          scrollLeft = nextScroll;
        }
      });
    }
  }

  function fitSong(): void {
    zoom = 1;
    noteDetails.clear();
    cacheMeta.clear();
    noteStatusSuffix = '';
    if (lanesEl) {
      lanesEl.scrollLeft = 0;
      scrollLeft = 0;
    }
  }

  function focusRange(): void {
    if (!useRange) return;
    const start = clamp(rangeStart, 0, duration);
    const span = Math.max(0.1, Math.min(rangeLength, duration - start));
    const nextZoom = clamp((duration / span) * 0.9, 1, 128);
    zoom = nextZoom;
    if (lanesEl) {
      const nextTW = Math.min(200000, Math.max(100, lanesWidth - headWidth) * nextZoom);
      const nextScroll = Math.max(0, (start / duration) * nextTW - 20);
      requestAnimationFrame(() => {
        if (lanesEl) {
          lanesEl.scrollLeft = nextScroll;
          scrollLeft = nextScroll;
        }
      });
    }
  }

  function clearRange(): void {
    useRange = false;
    rangeStart = 0;
    playhead = 0;
    onclearrange?.();
  }

  function jumpToPartStart(): void {
    const idx = parts.findIndex((p) => p.id === selected);
    const p = parts[idx];
    if (!p) return;
    if (lanesEl) {
      lanesEl.scrollTop = Math.max(0, idx * rowHeight - rowHeight);
      scrollTop = lanesEl.scrollTop;
    }
    const pa = song.analysis.parts.find((x) => x.id === p.id);
    const firstNote = p.first ?? pa?.activity?.[0]?.[0] ?? 0;
    const t = clamp(firstNote / effectiveSpeed, 0, duration);
    playhead = t;
    onseek?.(t, playing, useRange);
    revealCursor(t);
  }

  function revealCursor(pos = playhead): void {
    const el = lanesEl;
    if (!el) return;
    const x = (pos / duration) * timeWidth;
    const visW = Math.max(1, lanesWidth - headWidth);
    if (x < el.scrollLeft || x > el.scrollLeft + visW - 30) {
      el.scrollLeft = Math.max(0, x - visW * 0.25);
      scrollLeft = el.scrollLeft;
    }
  }

  // Reveal selected track when selected changes
  let prevSelected: string | null = null;
  $effect(() => {
    const id = selected;
    if (id && id !== prevSelected && lanesEl) {
      prevSelected = id;
      const idx = parts.findIndex((p) => p.id === id);
      if (idx >= 0) {
        const top = 31 + idx * rowHeight;
        if (top < lanesEl.scrollTop + 31 || top + rowHeight > lanesEl.scrollTop + lanesHeight) {
          lanesEl.scrollTop = Math.max(0, idx * rowHeight - rowHeight);
          scrollTop = lanesEl.scrollTop;
        }
      }
    }
  });

  // Follow playback cursor
  $effect(() => {
    if (playing && followPlayback && !drag) {
      revealCursor(playhead);
    }
  });

  // High-resolution MIDI note fetching when zoomed in
  let lastSongId = '';
  $effect(() => {
    if (song.midiId !== lastSongId) {
      lastSongId = song.midiId;
      zoom = 1;
      noteDetails.clear();
      cacheMeta.clear();
      noteStatusSuffix = '';
      if (lanesEl) {
        lanesEl.scrollTop = 0;
        lanesEl.scrollLeft = 0;
        scrollTop = 0;
        scrollLeft = 0;
      }
    }
  });

  $effect(() => {
    const midiId = song.midiId;
    const z = zoom;
    const sStart = clamp((scrollLeft / timeWidth) * song.duration, 0, song.duration);
    const sEnd = clamp(((scrollLeft + Math.max(1, lanesWidth - headWidth)) / timeWidth) * song.duration, 0, song.duration);
    const ids = visibleParts.map((p) => p.id).slice(0, 64);

    clearTimeout(noteTimer);
    noteAbort?.abort();
    ++noteRequestId;

    if (z <= 1 || !ids.length || sEnd <= sStart) return;

    const needsFetch = ids.some((id) => {
      const m = cacheMeta.get(id);
      if (!m) return true;
      return sStart < m.start || sEnd > m.end || z > m.zoom * 1.6;
    });
    if (!needsFetch) return;

    const reqId = noteRequestId;
    const pad = (sEnd - sStart) * 0.2;
    const reqStart = Math.max(0, sStart - pad);
    const reqEnd = Math.min(song.duration, sEnd + pad);

    noteTimer = setTimeout(async () => {
      const ac = new AbortController();
      noteAbort = ac;
      try {
        const data = await fetchMidiNotes(midiId, reqStart, reqEnd, ids, ac.signal);
        if (reqId !== noteRequestId || song.midiId !== midiId) return;
        for (const [id, notes] of Object.entries(data.parts ?? {})) {
          noteDetails.set(id, notes);
          cacheMeta.set(id, { start: reqStart, end: reqEnd, zoom: z });
        }
        while (noteDetails.size > 96) {
          const oldest = noteDetails.keys().next().value;
          if (!oldest) break;
          noteDetails.delete(oldest);
          cacheMeta.delete(oldest);
        }
        noteStatusSuffix = data.sampled ? ' · zoom further for every note' : '';
      } catch (err) {
        if (err instanceof DOMException && err.name === 'AbortError') return;
        if (reqId === noteRequestId) noteStatusSuffix = ' · note overview (detail unavailable)';
      }
    }, 140);
  });

  function timeAt(clientX: number): number {
    const rect = rulerEl?.getBoundingClientRect();
    if (!rect) return 0;
    return clamp(((clientX - rect.left) / timeWidth) * duration, 0, duration);
  }

  function handlePointerDown(e: PointerEvent, partId?: string): void {
    if (e.button !== 0) return;
    e.preventDefault();
    if (partId) onselect?.(partId);
    const t = timeAt(e.clientX);
    drag = {
      pointerId: e.pointerId,
      start: t,
      range: e.shiftKey,
      wasPlaying: playing,
      rangeEnd: t
    };
    if (drag.range) {
      useRange = true;
      rangeStart = t;
      rangeLength = 0.1;
    }
    playhead = t;
    lanesEl?.setPointerCapture?.(e.pointerId);
  }

  function handlePointerMove(e: PointerEvent): void {
    if (!drag || e.pointerId !== drag.pointerId) return;
    const el = lanesEl;
    if (el) {
      const rect = el.getBoundingClientRect();
      if (e.clientX > rect.right - 24) {
        el.scrollLeft += 18;
        scrollLeft = el.scrollLeft;
      } else if (e.clientX < rect.left + headWidth + 18) {
        el.scrollLeft = Math.max(0, el.scrollLeft - 18);
        scrollLeft = el.scrollLeft;
      }
    }
    const t = timeAt(e.clientX);
    playhead = t;
    if (drag.range) {
      const a = Math.min(drag.start, t);
      const b = Math.max(drag.start, t);
      drag.rangeEnd = b;
      rangeStart = a;
      rangeLength = Math.max(0.1, b - a);
    }
  }

  function handlePointerUp(e: PointerEvent): void {
    if (!drag || e.pointerId !== drag.pointerId) return;
    const current = drag;
    drag = null;
    if (lanesEl?.hasPointerCapture?.(e.pointerId)) lanesEl.releasePointerCapture(e.pointerId);
    if (current.range) {
      const a = Math.min(current.start, playhead);
      const b = Math.max(current.start, playhead);
      const len = Math.max(1, Math.round((b - a) * 10) / 10);
      rangeStart = Number(a.toFixed(2));
      rangeLength = len;
      useRange = true;
      playhead = rangeStart;
      onseek?.(rangeStart, false, true);
    } else {
      const t = timeAt(e.clientX);
      playhead = t;
      onseek?.(t, current.wasPlaying, false);
    }
  }

  function handlePointerCancel(): void {
    drag = null;
  }

  function handleKeyDown(e: KeyboardEvent): void {
    if (e.target !== lanesEl) return;
    if (e.code === 'Space') {
      e.preventDefault();
      if (!e.repeat) ontoggleplay?.();
    } else if (e.code === 'Escape') {
      e.preventDefault();
      clearRange();
    } else if (['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(e.code)) {
      e.preventDefault();
      const target =
        e.code === 'Home'
          ? 0
          : e.code === 'End'
            ? duration
            : clamp(playhead + (e.code === 'ArrowRight' ? 1 : -1) * (e.shiftKey ? 10 : 1), 0, duration);
      playhead = target;
      onseek?.(target, playing, useRange);
    }
  }

  // Non-passive wheel handler for Ctrl+wheel zoom and Shift+wheel horizontal scroll
  $effect(() => {
    const el = lanesEl;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      if (e.ctrlKey || e.metaKey) {
        e.preventDefault();
        const anchorX = e.clientX - el.getBoundingClientRect().left;
        setZoom(zoom * Math.exp(-e.deltaY * 0.005), anchorX);
      } else if (e.shiftKey && !e.deltaX) {
        e.preventDefault();
        el.scrollLeft += e.deltaY;
        scrollLeft = el.scrollLeft;
      }
    };
    el.addEventListener('wheel', onWheel, { passive: false });
    return () => el.removeEventListener('wheel', onWheel);
  });

  onDestroy(() => {
    clearTimeout(noteTimer);
    noteAbort?.abort();
  });

  function trackColor(p: Part): string {
    if (p.isDrums) return 'var(--green)';
    if (p.role === 'bass') return 'var(--amber)';
    if (p.role === 'chords') return 'var(--violet)';
    return 'var(--blue)';
  }

  function notesForSvg(p: Part, pa: PartAnalysisExt | undefined): [number, number, number][] {
    return noteDetails.get(p.id) ?? pa?.activity ?? [];
  }

  function pitchBounds(pa: PartAnalysisExt | undefined, data: [number, number, number][]): [number, number] {
    const rm = pa?.range_midi ?? [];
    const pitches = rm.length ? rm : data.map((n) => n[2]);
    const lo = Math.min(48, ...pitches);
    const hi = Math.max(72, ...pitches);
    return [lo, hi];
  }
</script>

<div class="ytpmv-timeline">
  <div class="timeline-toolbar">
    <div class="timeline-actions">
      <button type="button" onclick={fitSong}>Fit song</button>
      <button type="button" aria-label="Zoom out" onclick={() => setZoom(zoom / 1.5)}>−</button>
      <label class="zoom-label">
        Zoom
        <input
          type="range"
          min="0"
          max="70"
          step="1"
          value={zoomSliderValue}
          aria-label="Timeline zoom"
          oninput={(e) => setZoom(2 ** (Number(e.currentTarget.value) / 10))}
        />
      </label>
      <button type="button" aria-label="Zoom in" onclick={() => setZoom(zoom * 1.5)}>+</button>
      <output class="zoom-value">{Math.round(zoom * 100)}%</output>
      <button type="button" disabled={!useRange} onclick={focusRange}>Focus range</button>
      <button type="button" hidden={!useRange} onclick={clearRange}>Clear range</button>
      <button type="button" disabled={!selected} onclick={jumpToPartStart}>Part start</button>
      <label class="timeline-follow">
        <input type="checkbox" bind:checked={followPlayback} /> Follow playback
      </label>
    </div>
    <div class="timeline-readout">
      <span class="pos" aria-live="off">{fmtTime(playhead, true)}</span>
      <span class="span">{parts.length} tracks · {fmtTime(visStart)}–{fmtTime(visEnd)} of {fmtTime(duration)}{noteStatusSuffix}</span>
    </div>
  </div>

  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    bind:this={lanesEl}
    bind:clientWidth={lanesWidth}
    bind:clientHeight={lanesHeight}
    class="track-lanes"
    class:many-tracks={parts.length > 6}
    role="region"
    aria-label="Scrollable MIDI timeline"
    aria-describedby="timeline-help"
    tabindex="0"
    style:--track-head-width="{headWidth}px"
    style:--track-height="{rowHeight}px"
    onscroll={() => {
      if (!lanesEl) return;
      scrollLeft = lanesEl.scrollLeft;
      scrollTop = lanesEl.scrollTop;
    }}
    onpointermove={handlePointerMove}
    onpointerup={handlePointerUp}
    onpointercancel={handlePointerCancel}
    onkeydown={handleKeyDown}
  >
    <div class="timeline-content" style:width="{headWidth + timeWidth}px" style:--cursor-x="{cursorLeftPx}px">
      <div class="track-ruler">
        <span>Tracks</span>
        <button
          bind:this={rulerEl}
          type="button"
          class="time-ruler"
          aria-label="Seek or drag to set preview start"
          onpointerdown={(e) => handlePointerDown(e)}
        >
          <span
            class="timeline-range"
            hidden={!useRange}
            style:left="{(clampedRangeStart / duration) * 100}%"
            style:width="{((clampedRangeEnd - clampedRangeStart) / duration) * 100}%"
          ></span>
          <span class="timeline-ticks">
            {#each ticks as t (t)}
              <span style:left="{(t / duration) * 100}%">{fmtTime(t, tickStep < 1)}</span>
            {/each}
          </span>
        </button>
      </div>

      <div class="timeline-rows">
        {#if topSpacerPx > 0}<div class="timeline-spacer" style:height="{topSpacerPx}px"></div>{/if}

        {#each visibleParts as p (p.id)}
          {@const pa = song.analysis.parts.find((x) => x.id === p.id)}
          {@const onChip = isOnChip(song.analysis, pa, p, chip, synth)}
          {@const toneText = toneLabel(song.analysis, pa, p, chip, synth)}
          {@const svgNotes = notesForSvg(p, pa)}
          {@const [lo, hi] = pitchBounds(pa, svgNotes)}
          {@const isBusy = busyParts.has(p.id)}
          <div
            class="track"
            class:selected={selected === p.id}
            class:muted={p.mute}
            class:solo={p.solo}
            data-track={p.id}
            aria-busy={isBusy}
            style:--track-color={trackColor(p)}
          >
            <div class="track-head">
              <button
                type="button"
                class="track-name"
                aria-pressed={selected === p.id}
                title="{p.instrument} · {onChip ? toneText : p.corpus || defaultVoice || 'no voice'}"
                onclick={() => onselect?.(p.id)}
              >
                <b>{p.instrument || p.name}</b>
                <small>{onChip ? toneText : p.corpus || defaultVoice || 'no voice'}</small>
              </button>

              <div class="track-switches">
                <button
                  type="button"
                  data-track-flag="mute"
                  aria-label="Mute {p.instrument}"
                  aria-pressed={p.mute}
                  disabled={isBusy}
                  onclick={() => onflag?.(p.id, 'mute')}
                >M</button>
                <button
                  type="button"
                  data-track-flag="solo"
                  aria-label="Solo {p.instrument}"
                  aria-pressed={p.solo}
                  disabled={isBusy}
                  onclick={() => onflag?.(p.id, 'solo')}
                >S</button>
              </div>

              <div class="track-cast">
                {#if !onChip}
                  <button
                    type="button"
                    class="track-sample"
                    data-track-sound={p.id}
                    title="Open instrument keyboard: {p.text || 'no sample'} · take {p.take + 1}"
                    onclick={(e) => {
                      onselect?.(p.id);
                      onopensound?.(p.id, e.currentTarget);
                    }}
                  >{p.text || 'Choose sound'} · take {p.take + 1}</button>
                {/if}
                {#if !onChip && !synth}
                  <select
                    data-track-corpus={p.id}
                    aria-label="Corpus for {p.instrument} track"
                    title={p.corpus ? `Track voice: ${p.corpus}` : `Follows default voice: ${defaultVoice || 'none'}`}
                    disabled={isBusy}
                    value={p.corpus}
                    onchange={(e) => oncorpuschange?.(p.id, e.currentTarget.value)}
                  >
                    <optgroup label="Song default">
                      <option value="">{defaultVoice || 'unavailable'}</option>
                    </optgroup>
                    <optgroup label="Track override">
                      {#each $corpora as c (c.name)}<option value={c.name}>{c.name}</option>{/each}
                      {#if p.corpus && !$corpora.some((c) => c.name === p.corpus)}
                        <option value={p.corpus}>{p.corpus} (not installed)</option>
                      {/if}
                    </optgroup>
                  </select>
                {/if}
                {#if onChip}
                  <button
                    type="button"
                    class="track-tone"
                    data-track-sound={p.id}
                    title="Open instrument keyboard: {toneText}"
                    onclick={(e) => {
                      onselect?.(p.id);
                      onopensound?.(p.id, e.currentTarget);
                    }}
                  >{toneText}</button>
                {/if}
              </div>
            </div>

            <button
              type="button"
              class="track-region"
              aria-label="Select or seek in {p.instrument}"
              aria-pressed={selected === p.id}
              onpointerdown={(e) => handlePointerDown(e, p.id)}
            >
              <span class="track-caption">{onChip ? toneText : p.text || 'Choose a sample'}</span>
              <svg viewBox="0 0 {Math.max(0.001, song.duration)} 44" preserveAspectRatio="none" role="img" aria-label="{p.instrument} MIDI notes">
                {#each svgNotes as n, i (i)}
                  {@const start = Math.max(0, n[0])}
                  {@const w = Math.max(0.001, Math.min(song.duration - start, n[1]))}
                  {@const y = 8 + ((hi - n[2]) / Math.max(1, hi - lo)) * 24}
                  <rect x={start} {y} width={w} height="3" rx="0.1" vector-effect="non-scaling-stroke" />
                {/each}
              </svg>
            </button>
          </div>
        {:else}
          <div class="none">{empty}</div>
        {/each}

        {#if bottomSpacerPx > 0}<div class="timeline-spacer" style:height="{bottomSpacerPx}px"></div>{/if}
      </div>

      <div class="timeline-cursor" aria-hidden="true"></div>
    </div>
  </div>

  <details id="timeline-help" class="timeline-help">
    <summary>Shortcuts &amp; navigation</summary>
    <p>Space: play / pause · Wheel: tracks · Shift + wheel: time · Ctrl + wheel: zoom · Drag: seek · Shift + drag: playback range · Esc: clear range</p>
  </details>
</div>

<style>
  .ytpmv-timeline { background: var(--surface); border-bottom: 1px solid var(--line); }
  .timeline-toolbar { display: flex; justify-content: space-between; align-items: center; flex-wrap: wrap; gap: .4rem 1rem; padding: .5rem .7rem; border-bottom: 1px solid var(--line-2); }
  .timeline-actions { display: flex; align-items: center; gap: .35rem; flex-wrap: wrap; }
  .timeline-actions button { min-height: 29px; font-size: .66rem; padding: .3rem .5rem; border-radius: 3px; }
  .zoom-label { display: flex; align-items: center; gap: .35rem; font-size: .65rem; color: var(--muted); }
  .zoom-label input { width: 90px; min-width: 0; }
  .zoom-value { font-size: .64rem; color: var(--muted); min-width: 3.4rem; }
  .timeline-follow { display: flex; align-items: center; gap: .35rem; font-size: .65rem; color: var(--muted); }
  .timeline-follow input { accent-color: var(--green); }
  .timeline-readout { display: flex; gap: .8rem; flex-wrap: wrap; align-items: center; font-size: .65rem; color: var(--muted); }
  .pos { color: var(--yellow); font-variant-numeric: tabular-nums; min-width: 5.5rem; }

  .track-lanes {
    width: 100%; max-width: 100%; max-height: clamp(240px, 48vh, 560px); overflow: auto;
    overscroll-behavior: contain; scrollbar-gutter: stable; position: relative; min-height: 130px; resize: vertical;
  }
  .track-lanes.many-tracks { height: clamp(280px, 48vh, 560px); }
  .track-lanes:focus-visible { outline: 2px solid var(--yellow); outline-offset: -2px; }
  .timeline-content { position: relative; min-width: 100%; isolation: isolate; }
  .timeline-spacer { pointer-events: none; }

  .track-ruler, .track { display: grid; grid-template-columns: var(--track-head-width) minmax(0, 1fr); border-bottom: 1px solid var(--line-2); }
  .track-ruler { position: sticky; top: 0; z-index: 10; background: var(--raised); height: 31px; font-size: .66rem; color: var(--muted); }
  .track-ruler > span { position: sticky; left: 0; z-index: 12; padding: .45rem .75rem; background: var(--raised); border-right: 1px solid var(--line-2); }
  .time-ruler { display: block; position: relative; padding: 0; border: 0; border-radius: 0; background: var(--raised); color: var(--muted); font-size: .66rem; overflow: hidden; cursor: crosshair; touch-action: none; }
  .timeline-ticks { display: block; position: absolute; inset: 0; pointer-events: none; }
  .timeline-ticks > span { position: absolute; top: 0; height: 100%; padding: 6px 4px; border-left: 1px solid var(--line-2); white-space: nowrap; }
  .timeline-range { position: absolute; top: 0; bottom: 0; background: color-mix(in srgb, var(--yellow) 18%, transparent); border-left: 1px solid var(--yellow); border-right: 1px solid var(--yellow); pointer-events: none; }

  .track { height: var(--track-height); min-height: var(--track-height); }
  .track-head {
    position: sticky; left: 0; z-index: 9; height: var(--track-height); min-width: 0; overflow: hidden;
    display: grid; grid-template-columns: minmax(0, 1fr) auto; grid-template-areas: 'name switches' 'cast cast';
    gap: .35rem .5rem; padding: .4rem .6rem; align-content: center;
    border-left: 3px solid var(--track-color); border-right: 1px solid var(--line-2); background: var(--surface);
  }
  .track.selected .track-head { background: var(--raised); }
  .track-name {
    grid-area: name; min-width: 0; overflow: hidden; color: var(--text); text-align: left;
    padding: 0; border: 0; border-radius: 0; background: transparent; white-space: normal;
  }
  .track-name:hover:not(:disabled) { background: transparent; }
  .track-name b { font-size: .74rem; font-weight: 500; display: block; width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .track-name small { display: none; }
  .track.selected .track-name b { color: var(--yellow); }
  .track-switches { grid-area: switches; display: flex; gap: .2rem; }
  .track-switches button { min-width: 22px; font-size: .65rem; padding: .15rem .2rem; min-height: 24px; border-radius: 3px; }
  .track-switches button[aria-pressed='true'] { color: var(--yellow); border-color: var(--yellow); }
  .track.solo .track-switches button[data-track-flag='solo'] { color: var(--green); border-color: var(--green); }

  .track-cast { grid-area: cast; width: 100%; display: flex; gap: .4rem; min-width: 0; }
  .track-cast > * { flex: 1; width: 0; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .track-sample, .track-tone { text-align: left; justify-content: flex-start; color: var(--track-color); font-size: .68rem; padding: .28rem .45rem; border-radius: 4px; min-height: 29px; }
  .track-cast select { font-size: .66rem; min-height: 29px; padding: .25rem 1.4rem .25rem .35rem; border-radius: 4px; }

  .track-region {
    --grid-line: var(--line); position: relative; display: flex; flex-direction: column; justify-content: center;
    min-width: 0; height: var(--track-height); margin: 0; padding: .4rem 0; border: 0; border-radius: 0;
    text-align: left; color: var(--track-color); cursor: crosshair; touch-action: pan-y; overflow: hidden;
    background: repeating-linear-gradient(90deg, transparent 0, transparent calc(12.5% - 1px), var(--grid-line) calc(12.5% - 1px), var(--grid-line) 12.5%), var(--bg);
  }
  .track.selected .track-region, .track-region:hover:not(:disabled) {
    background: repeating-linear-gradient(90deg, transparent 0, transparent calc(12.5% - 1px), var(--grid-line) calc(12.5% - 1px), var(--grid-line) 12.5%), var(--surface);
  }
  .track.muted .track-region { opacity: .38; }
  .track-caption {
    display: block; color: var(--text); font-size: .62rem; padding: .1rem .35rem;
    background: color-mix(in srgb, var(--track-color) 16%, var(--surface));
    border-radius: 3px 3px 0 0; width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
  }
  .track-region svg { width: 100%; height: 32px; flex: 1; min-height: 0; display: block; background: color-mix(in srgb, var(--track-color) 10%, var(--surface)); }
  .track-region rect { fill: currentColor; stroke: currentColor; stroke-width: .5px; }

  .timeline-cursor { position: absolute; top: 0; bottom: 0; left: var(--cursor-x); width: 1px; background: var(--yellow); z-index: 8; pointer-events: none; }
  .timeline-help { padding: .4rem .75rem; color: var(--muted); font-size: .62rem; border-top: 1px solid var(--line); }
  .timeline-help summary { cursor: pointer; }
  .timeline-help p { margin: .5rem 0 .2rem; line-height: 1.6; }
  .none { padding: 1.5rem; font-size: .8rem; color: var(--muted); }

  @media (max-width: 650px) {
    .track-lanes { max-height: 52vh; }
    .track-lanes.many-tracks { height: 42vh; min-height: 210px; }
    .track-cast { flex-wrap: wrap; }
    .track-cast > * { flex-basis: 100%; min-height: 28px; }
  }
</style>
