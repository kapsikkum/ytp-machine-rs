<script lang="ts">
  import { onMount } from 'svelte';
  import { api, errorText } from '#lib/api.ts';
  import type { CorpusClip, CorpusWaveform } from '#lib/types.ts';

  interface Props {
    corpusName: string;
    sourceId: number | null;
    zoom: number;
    gain: number;
    playhead: number;
    clips: CorpusClip[];
    selected: CorpusClip | null;
    selStart: number | null;
    selEnd: number | null;
    addStart: number | null;
    addEnd: number | null;
    onUpdateSelectedSpan: (start: number, end: number) => void;
    onUpdateAddSpan: (start: number, end: number) => void;
    onSeek: (time: number) => void;
    onZoomChange: (zoom: number) => void;
  }

  let {
    corpusName,
    sourceId,
    zoom,
    gain,
    playhead,
    clips,
    selected,
    selStart,
    selEnd,
    addStart,
    addEnd,
    onUpdateSelectedSpan,
    onUpdateAddSpan,
    onSeek,
    onZoomChange
  }: Props = $props();

  type DragMode = 'sel-start' | 'sel-end' | 'add-or-seek' | null;

  let canvas = $state<HTMLCanvasElement>();
  let waveform = $state<CorpusWaveform | null>(null);
  let loading = $state(false);
  let fetchError = $state('');

  let dragMode = $state<DragMode>(null);
  let hoverEdge = $state<'start' | 'end' | null>(null);
  let frozenView = $state<{ start: number; dur: number } | null>(null);
  let dragAnchorTime = 0;
  let dragStartX = 0;
  let didDrag = false;

  const MIN_SPAN = 0.005;
  const EDGE_HIT_PX = 8;

  const targetView = $derived.by(() => {
    if (selected) {
      const s = selStart ?? selected.start_time;
      const e = selEnd ?? selected.end_time;
      const lo = Math.min(s, e);
      const hi = Math.max(s, e);
      const start = Math.max(0, lo - zoom);
      const dur = Math.max(0.3, hi + zoom - start);
      return { start, dur };
    }
    const start = Math.max(0, playhead - zoom);
    const dur = Math.max(0.3, zoom * 2);
    return { start, dur };
  });

  // Freeze the window during an edge drag so the canvas coordinate scale stays stable under the pointer.
  const activeView = $derived(frozenView ?? targetView);

  let lastSourceKey = '';
  $effect(() => {
    const key = `${corpusName}:${sourceId ?? ''}`;
    if (key !== lastSourceKey) {
      lastSourceKey = key;
      waveform = null;
      fetchError = '';
      frozenView = null;
      dragMode = null;
    }
  });

  $effect(() => {
    const name = corpusName;
    const sid = sourceId;
    const start = Number(activeView.start.toFixed(3));
    const dur = Number(activeView.dur.toFixed(3));

    if (!name || sid === null || !(dur > 0)) {
      waveform = null;
      loading = false;
      fetchError = '';
      return;
    }

    const controller = new AbortController();
    loading = true;
    const timer = window.setTimeout(async () => {
      try {
        const res = await api.corpora.waveform(
          name,
          { source_id: sid, start, duration: dur, buckets: 400 },
          controller.signal
        );
        if (!controller.signal.aborted) {
          waveform = res;
          fetchError = '';
        }
      } catch (e) {
        if (e instanceof DOMException && e.name === 'AbortError') return;
        if (!controller.signal.aborted) {
          fetchError = errorText(e);
        }
      } finally {
        if (!controller.signal.aborted) {
          loading = false;
        }
      }
    }, 60);

    return () => {
      window.clearTimeout(timer);
      controller.abort();
    };
  });

  function timeToX(t: number, width: number, view: { start: number; dur: number }): number {
    return ((t - view.start) / view.dur) * width;
  }

  function xToTime(x: number, width: number, view: { start: number; dur: number }): number {
    return Math.max(0, view.start + (x / width) * view.dur);
  }

  function draw() {
    const c = canvas;
    if (!c) return;
    const w = c.clientWidth;
    const h = c.clientHeight;
    if (w <= 0 || h <= 0) return;

    const dpr = window.devicePixelRatio || 1;
    const targetW = Math.round(w * dpr);
    const targetH = Math.round(h * dpr);
    if (c.width !== targetW || c.height !== targetH) {
      c.width = targetW;
      c.height = targetH;
    }

    const ctx = c.getContext('2d');
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    // Dark background + center axis
    ctx.fillStyle = '#0a0a0b';
    ctx.fillRect(0, 0, w, h);
    ctx.strokeStyle = '#25252a';
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.moveTo(0, h / 2);
    ctx.lineTo(w, h / 2);
    ctx.stroke();

    if (!corpusName || sourceId === null) {
      ctx.fillStyle = '#5a5a62';
      ctx.font = '12px "Roboto Mono", monospace';
      ctx.textAlign = 'center';
      ctx.fillText('no video selected — choose a corpus and source above', w / 2, h / 2 - 10);
      return;
    }

    const view = activeView;
    const viewEnd = view.start + view.dur;

    // Grey neighbour clip markers / boundaries
    ctx.font = '10px "Roboto Mono", monospace';
    ctx.textAlign = 'left';
    for (const clip of clips) {
      if (clip.end_time <= view.start || clip.start_time >= viewEnd) continue;
      if (selected && clip.id === selected.id && clip.kind === selected.kind) continue;

      const x0 = timeToX(clip.start_time, w, view);
      const x1 = timeToX(clip.end_time, w, view);
      const cx0 = Math.max(0, x0);
      const cx1 = Math.min(w, x1);

      ctx.fillStyle = clip.kind === 'noise' ? 'rgba(196, 161, 255, 0.08)' : 'rgba(141, 141, 150, 0.10)';
      ctx.fillRect(cx0, 0, Math.max(1, cx1 - cx0), h);

      ctx.strokeStyle = '#4a4a52';
      ctx.lineWidth = 1;
      if (x0 >= 0 && x0 <= w) {
        ctx.beginPath();
        ctx.moveTo(x0, 0);
        ctx.lineTo(x0, h);
        ctx.stroke();
      }
      if (x1 >= 0 && x1 <= w) {
        ctx.beginPath();
        ctx.moveTo(x1, 0);
        ctx.lineTo(x1, h);
        ctx.stroke();
      }

      if (cx1 - cx0 > 20) {
        ctx.save();
        ctx.beginPath();
        ctx.rect(cx0 + 2, 0, cx1 - cx0 - 4, h);
        ctx.clip();
        ctx.fillStyle = '#8d8d96';
        ctx.fillText(clip.word, cx0 + 4, 13);
        ctx.restore();
      }
    }

    // New clip span ("Add a missing word")
    if (addStart !== null && addEnd !== null && addEnd > addStart) {
      const ax0 = timeToX(addStart, w, view);
      const ax1 = timeToX(addEnd, w, view);
      const cax0 = Math.max(0, ax0);
      const cax1 = Math.min(w, ax1);
      if (cax1 > cax0) {
        ctx.fillStyle = 'rgba(125, 211, 252, 0.16)';
        ctx.fillRect(cax0, 0, cax1 - cax0, h);
      }
      ctx.strokeStyle = '#7dd3fc';
      ctx.lineWidth = 1.5;
      for (const x of [ax0, ax1]) {
        if (x >= 0 && x <= w) {
          ctx.beginPath();
          ctx.moveTo(x, 0);
          ctx.lineTo(x, h);
          ctx.stroke();
        }
      }
      if (cax1 - cax0 > 26) {
        ctx.fillStyle = '#7dd3fc';
        ctx.fillText('new', cax0 + 4, h - 8);
      }
    }

    // Waveform min/max bars
    if (waveform && waveform.peaks.length > 0 && waveform.duration > 0) {
      const peaks = waveform.peaks;
      const n = peaks.length;
      const midY = h / 2;
      const ampH = h * 0.44;
      ctx.fillStyle = '#c8c8d0';
      for (let i = 0; i < n; i++) {
        const bStart = waveform.start + (i / n) * waveform.duration;
        const bEnd = waveform.start + ((i + 1) / n) * waveform.duration;
        const bx0 = timeToX(bStart, w, view);
        const bx1 = timeToX(bEnd, w, view);
        if (bx1 < 0 || bx0 > w) continue;

        const [minV, maxV] = peaks[i];
        const scaledMax = Math.max(-1, Math.min(1, maxV * gain));
        const scaledMin = Math.max(-1, Math.min(1, minV * gain));
        const yTop = midY - scaledMax * ampH;
        const yBot = midY - scaledMin * ampH;
        const barH = Math.max(1, yBot - yTop);
        const barW = Math.max(1, bx1 - bx0 - 0.25);
        ctx.fillRect(bx0, yTop, barW, barH);
      }
    }

    // Yellow selected clip highlight & draggable edges
    if (selected && selStart !== null && selEnd !== null && selEnd > selStart) {
      const sx0 = timeToX(selStart, w, view);
      const sx1 = timeToX(selEnd, w, view);
      const csx0 = Math.max(0, sx0);
      const csx1 = Math.min(w, sx1);
      if (csx1 > csx0) {
        ctx.fillStyle = 'rgba(255, 229, 0, 0.16)';
        ctx.fillRect(csx0, 0, csx1 - csx0, h);
      }

      const drawEdge = (x: number, active: boolean) => {
        if (x < -2 || x > w + 2) return;
        ctx.strokeStyle = '#ffe500';
        ctx.lineWidth = active ? 3 : 2;
        ctx.beginPath();
        ctx.moveTo(x, 0);
        ctx.lineTo(x, h);
        ctx.stroke();
        ctx.fillStyle = '#ffe500';
        ctx.fillRect(x - 3, 0, 6, 8);
        ctx.fillRect(x - 3, h - 8, 6, 8);
      };
      drawEdge(sx0, hoverEdge === 'start' || dragMode === 'sel-start');
      drawEdge(sx1, hoverEdge === 'end' || dragMode === 'sel-end');
    }

    // Green playhead line
    if (playhead >= view.start && playhead <= viewEnd) {
      const px = timeToX(playhead, w, view);
      ctx.strokeStyle = '#3ddc97';
      ctx.lineWidth = 1.5;
      ctx.beginPath();
      ctx.moveTo(px, 0);
      ctx.lineTo(px, h);
      ctx.stroke();
    }

    // Time ruler corners & status overlays
    ctx.fillStyle = '#5a5a62';
    ctx.font = '10px "Roboto Mono", monospace';
    ctx.textAlign = 'left';
    ctx.fillText(`${view.start.toFixed(2)}s`, 6, h - 6);
    ctx.textAlign = 'right';
    ctx.fillText(`${viewEnd.toFixed(2)}s`, w - 6, h - 6);

    if (fetchError) {
      ctx.fillStyle = '#ff5a5a';
      ctx.textAlign = 'center';
      ctx.fillText(fetchError, w / 2, 16);
    } else if (loading && !waveform) {
      ctx.fillStyle = '#5a5a62';
      ctx.textAlign = 'center';
      ctx.fillText('loading waveform…', w / 2, h / 2 - 10);
    }
  }

  $effect(() => {
    // Re-draw whenever any visual state changes
    void waveform;
    void loading;
    void fetchError;
    void gain;
    void playhead;
    void clips;
    void selected;
    void selStart;
    void selEnd;
    void addStart;
    void addEnd;
    void activeView;
    void hoverEdge;
    void dragMode;
    draw();
  });

  function hitTestEdge(x: number, width: number): 'start' | 'end' | null {
    if (!selected || selStart === null || selEnd === null || selEnd <= selStart) return null;
    const sx0 = timeToX(selStart, width, activeView);
    const sx1 = timeToX(selEnd, width, activeView);
    const d0 = Math.abs(x - sx0);
    const d1 = Math.abs(x - sx1);
    if (d0 <= EDGE_HIT_PX && (d1 > EDGE_HIT_PX || d0 <= d1)) return 'start';
    if (d1 <= EDGE_HIT_PX) return 'end';
    return null;
  }

  function pointerX(e: PointerEvent): number {
    if (!canvas) return 0;
    const rect = canvas.getBoundingClientRect();
    return Math.max(0, Math.min(rect.width, e.clientX - rect.left));
  }

  function handlePointerDown(e: PointerEvent) {
    if (e.button !== 0 || !canvas || !corpusName || sourceId === null) return;
    const w = canvas.clientWidth;
    if (w <= 0) return;
    const x = pointerX(e);
    const edge = hitTestEdge(x, w);

    if (edge === 'start') {
      dragMode = 'sel-start';
      frozenView = { ...activeView };
      canvas.setPointerCapture(e.pointerId);
      return;
    }
    if (edge === 'end') {
      dragMode = 'sel-end';
      frozenView = { ...activeView };
      canvas.setPointerCapture(e.pointerId);
      return;
    }

    dragMode = 'add-or-seek';
    dragStartX = x;
    dragAnchorTime = xToTime(x, w, activeView);
    didDrag = false;
    canvas.setPointerCapture(e.pointerId);
  }

  function handlePointerMove(e: PointerEvent) {
    if (!canvas || !corpusName || sourceId === null) return;
    const w = canvas.clientWidth;
    if (w <= 0) return;
    const x = pointerX(e);

    if (dragMode === null) {
      hoverEdge = hitTestEdge(x, w);
      return;
    }

    const t = xToTime(x, w, activeView);
    if (dragMode === 'sel-start' && selEnd !== null) {
      const clamped = Math.max(0, Math.min(t, selEnd - MIN_SPAN));
      onUpdateSelectedSpan(clamped, selEnd);
    } else if (dragMode === 'sel-end' && selStart !== null) {
      const clamped = Math.max(selStart + MIN_SPAN, t);
      onUpdateSelectedSpan(selStart, clamped);
    } else if (dragMode === 'add-or-seek') {
      if (!didDrag && Math.abs(x - dragStartX) >= 4) didDrag = true;
      if (didDrag) {
        const lo = Math.max(0, Math.min(dragAnchorTime, t));
        const hi = Math.max(lo + MIN_SPAN, Math.max(dragAnchorTime, t));
        onUpdateAddSpan(lo, hi);
      }
    }
  }

  function finishPointer(e: PointerEvent, allowSeek: boolean) {
    if (canvas && canvas.hasPointerCapture(e.pointerId)) {
      canvas.releasePointerCapture(e.pointerId);
    }
    if (allowSeek && dragMode === 'add-or-seek' && !didDrag) {
      onSeek(dragAnchorTime);
    }
    dragMode = null;
    frozenView = null;
    didDrag = false;
  }

  onMount(() => {
    const c = canvas;
    if (!c) return;
    draw();
    const ro = new ResizeObserver(draw);
    ro.observe(c);

    // Attach non-passive wheel listener directly so Ctrl+wheel always prevents browser page zoom.
    const onWheel = (e: WheelEvent) => {
      if (!e.ctrlKey && !e.metaKey) return;
      e.preventDefault();
      const factor = e.deltaY > 0 ? 1.15 : 1 / 1.15;
      const next = Math.max(0.15, Math.min(3, Math.round(zoom * factor * 100) / 100));
      onZoomChange(next);
    };
    c.addEventListener('wheel', onWheel, { passive: false });

    return () => {
      ro.disconnect();
      c.removeEventListener('wheel', onWheel);
    };
  });
</script>

<canvas
  bind:this={canvas}
  style:cursor={dragMode === 'sel-start' || dragMode === 'sel-end' || hoverEdge !== null ? 'ew-resize' : 'crosshair'}
  onpointerdown={handlePointerDown}
  onpointermove={handlePointerMove}
  onpointerup={(e) => finishPointer(e, true)}
  onpointercancel={(e) => finishPointer(e, false)}
  onpointerleave={() => {
    if (dragMode === null) hoverEdge = null;
  }}
></canvas>

<style>
  canvas {
    width: 100%;
    height: 130px;
    display: block;
    background: #0a0a0b;
    border: 1px solid var(--line);
    border-radius: 8px;
    touch-action: none;
    user-select: none;
  }
</style>
