<script lang="ts">
  import { onMount } from 'svelte';
  import { api, errorText, type RichCorpusClip, type RichCorpusWaveform, type SpectrogramData } from '#lib/api.ts';

  interface Props {
    corpusName: string;
    sourceId: number | null;
    zoom: number;
    gain: number;
    playhead: number;
    followTime?: number | null;
    spectrogram?: boolean;
    clips: RichCorpusClip[];
    selected: RichCorpusClip | null;
    selStart: number | null;
    selEnd: number | null;
    addStart: number | null;
    addEnd: number | null;
    onUpdateSelectedSpan: (start: number, end: number) => void;
    onUpdateAddSpan: (start: number, end: number) => void;
    onSeek: (time: number) => void;
    onZoomChange: (zoom: number) => void;
    onViewChange?: (view: { start: number; end: number }) => void;
  }

  let {
    corpusName,
    sourceId,
    zoom,
    gain,
    playhead,
    followTime = null,
    spectrogram = false,
    clips,
    selected,
    selStart,
    selEnd,
    addStart,
    addEnd,
    onUpdateSelectedSpan,
    onUpdateAddSpan,
    onSeek,
    onZoomChange,
    onViewChange
  }: Props = $props();

  type DragMode = 'sel-start' | 'sel-end' | 'add-or-seek' | null;

  let canvas = $state<HTMLCanvasElement>();
  let waveform = $state<RichCorpusWaveform | null>(null);
  let loading = $state(false);
  let fetchError = $state('');

  let dragMode = $state<DragMode>(null);
  let hoverEdge = $state<'start' | 'end' | null>(null);
  let hoverT = $state<number | null>(null);
  let hoverFreq = $state<number | null>(null);
  let frozenView = $state<{ start: number; dur: number } | null>(null);
  let dragAnchorTime = 0;
  let dragStartX = 0;
  let didDrag = false;

  const MIN_SPAN = 0.005;
  const EDGE_HIT_PX = 8;

  const targetView = $derived.by(() => {
    if (followTime !== null) {
      const start = Math.max(0, followTime - zoom * 0.4);
      const dur = Math.max(0.3, zoom * 2);
      return { start, dur };
    }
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

  $effect(() => {
    onViewChange?.({ start: activeView.start, end: activeView.start + activeView.dur });
  });

  let activeController: AbortController | null = null;
  let inFlightRange: { key: string; start: number; end: number; dur: number; spectro: boolean } | null = null;
  let loadedMeta: { key: string; start: number; end: number; dur: number; spectro: boolean } | null = null;

  function cancelWaveformFetch() {
    activeController?.abort();
    activeController = null;
    inFlightRange = null;
  }

  let lastSourceKey = '';
  $effect(() => {
    const key = `${corpusName}:${sourceId ?? ''}`;
    if (key !== lastSourceKey) {
      lastSourceKey = key;
      cancelWaveformFetch();
      waveform = null;
      loadedMeta = null;
      loading = false;
      fetchError = '';
      frozenView = null;
      dragMode = null;
      hoverT = null;
      hoverFreq = null;
    }
  });

  $effect(() => {
    const name = corpusName;
    const sid = sourceId;
    const viewStart = activeView.start;
    const viewDur = activeView.dur;
    const viewEnd = viewStart + viewDur;
    const wantSpectro = spectrogram;

    if (!name || sid === null || !(viewDur > 0)) {
      cancelWaveformFetch();
      waveform = null;
      loadedMeta = null;
      loading = false;
      fetchError = '';
      return;
    }

    const key = `${name}:${sid}`;
    const margin = Math.min(0.6, viewDur * 0.25);

    const covers = (r: { key: string; start: number; end: number; dur: number; spectro: boolean } | null) => {
      if (!r || r.key !== key || r.spectro !== wantSpectro) return false;
      // Re-fetch if zoom changed significantly (> 1.8x) so resolution stays sharp.
      const ratio = r.dur / (viewDur * 3);
      if (ratio < 0.5 || ratio > 2.2) return false;
      const leftOk = viewStart >= r.start + (r.start > 0 ? margin : 0);
      const rightOk = viewEnd <= r.end - margin;
      return leftOk && rightOk;
    };

    if (covers(loadedMeta)) {
      loading = false;
      return;
    }
    if (covers(inFlightRange)) {
      return;
    }

    // Fetch a 3x-wide window centered ahead of the view so continuous playback scrolls smoothly without going blank.
    const fetchStart = Number(Math.max(0, viewStart - viewDur * 0.5).toFixed(3));
    const fetchDur = Number(Math.max(0.6, viewDur * 3).toFixed(3));
    const buckets = wantSpectro ? 480 : 900;

    cancelWaveformFetch();
    const controller = new AbortController();
    activeController = controller;
    inFlightRange = { key, start: fetchStart, end: fetchStart + fetchDur, dur: fetchDur, spectro: wantSpectro };
    // Only dim/show "loading" when the current view is completely outside what we already have drawn.
    const hasVisibleOverlap =
      loadedMeta !== null &&
      loadedMeta.key === key &&
      loadedMeta.spectro === wantSpectro &&
      loadedMeta.end > viewStart &&
      loadedMeta.start < viewEnd;
    loading = !hasVisibleOverlap;

    void (async () => {
      try {
        const res = await api.corpora.waveform(
          name,
          { source_id: sid, start: fetchStart, duration: fetchDur, buckets, spectrogram: wantSpectro },
          controller.signal
        );
        if (!controller.signal.aborted) {
          waveform = res;
          loadedMeta = { key, start: res.start, end: res.start + res.duration, dur: fetchDur, spectro: wantSpectro };
          fetchError = '';
        }
      } catch (e) {
        if (e instanceof DOMException && e.name === 'AbortError') return;
        if (!controller.signal.aborted) {
          fetchError = errorText(e);
        }
      } finally {
        if (activeController === controller) {
          activeController = null;
          inFlightRange = null;
          loading = false;
        }
      }
    })();
  });

  function timeToX(t: number, width: number, view: { start: number; dur: number }): number {
    return ((t - view.start) / view.dur) * width;
  }

  function xToTime(x: number, width: number, view: { start: number; dur: number }): number {
    return Math.max(0, view.start + (x / width) * view.dur);
  }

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

  function drawSpectrogram(
    ctx: CanvasRenderingContext2D,
    data: SpectrogramData,
    wfStart: number,
    wfDur: number,
    view: { start: number; dur: number },
    w: number,
    h: number
  ) {
    const rows = data.values;
    const nFreq = data.bins || (rows[0]?.length ?? 0);
    if (!rows.length || !nFreq || !(wfDur > 0)) return;
    const rowH = h / nFreq;
    const dbSpan = Math.max(1, (data.db_max ?? 0) - (data.db_min ?? -80));
    const boost = (20 * Math.log10(Math.max(0.01, gain))) / dbSpan;
    for (let i = 0; i < rows.length; i++) {
      const bStart = wfStart + (i / rows.length) * wfDur;
      const bEnd = wfStart + ((i + 1) / rows.length) * wfDur;
      const rx0 = timeToX(bStart, w, view);
      const rx1 = timeToX(bEnd, w, view);
      if (rx1 < 0 || rx0 > w) continue;
      const colW = Math.max(1, rx1 - rx0 + 0.5);
      const row = rows[i];
      for (let f = 0; f < row.length; f++) {
        const val = row[f];
        ctx.fillStyle = spectrogramColor(val === 0 ? 0 : Math.min(1, Math.max(0, val + boost)));
        ctx.fillRect(rx0, h - (f + 1) * rowH, colW, Math.ceil(rowH));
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

  function drawGainHud(ctx: CanvasRenderingContext2D, w: number) {
    const db = 20 * Math.log10(Math.max(0.01, gain));
    const dbStr = `${db >= 0 ? '+' : ''}${db.toFixed(1)} dB`;
    let hud = `gain ${gain.toFixed(1)}× (${dbStr})`;
    const peakAbs =
      typeof waveform?.peak === 'number'
        ? waveform.peak
        : waveform?.peaks?.length
          ? waveform.peaks.reduce((m, [lo, hi]) => Math.max(m, Math.abs(lo), Math.abs(hi)), 0)
          : null;
    if (peakAbs !== null) {
      const peakDbfs = peakAbs > 1e-6 ? 20 * Math.log10(peakAbs) : -Infinity;
      hud += Number.isFinite(peakDbfs) && peakDbfs > -120 ? ` · peak ${peakDbfs.toFixed(1)} dBFS` : ' · peak -∞ dBFS';
    }

    const clippingNow = peakAbs !== null && peakAbs * gain >= 1;
    ctx.save();
    ctx.font = '10px "Roboto Mono", monospace';
    const padX = 7;
    const pillH = 17;
    const pillW = ctx.measureText(hud).width + padX * 2;
    const pillX = Math.max(6, w - pillW - 6);
    const pillY = 6;
    ctx.fillStyle = 'rgba(10, 10, 12, 0.84)';
    ctx.strokeStyle = clippingNow
      ? 'rgba(255, 90, 90, 0.8)'
      : gain > 1
        ? 'rgba(255, 229, 0, 0.55)'
        : 'rgba(255, 255, 255, 0.18)';
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.roundRect(pillX, pillY, pillW, pillH, 4);
    ctx.fill();
    ctx.stroke();
    ctx.fillStyle = clippingNow ? '#ffb020' : gain > 1 ? '#ffe500' : '#c8c8d0';
    ctx.textAlign = 'left';
    ctx.textBaseline = 'middle';
    ctx.fillText(hud, pillX + padX, pillY + pillH / 2 + 0.5);
    ctx.restore();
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

    ctx.fillStyle = '#0a0a0b';
    ctx.fillRect(0, 0, w, h);

    if (!spectrogram) {
      ctx.strokeStyle = '#25252a';
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(0, h / 2);
      ctx.lineTo(w, h / 2);
      ctx.stroke();
    }

    if (!corpusName || sourceId === null) {
      ctx.fillStyle = '#5a5a62';
      ctx.font = '12px "Roboto Mono", monospace';
      ctx.textAlign = 'center';
      ctx.fillText('no video selected — choose a corpus and source above', w / 2, h / 2 - 10);
      return;
    }

    const view = activeView;
    const viewEnd = view.start + view.dur;

    // Spectrogram or Waveform data first
    ctx.globalAlpha = loading ? 0.35 : 1;
    if (spectrogram && waveform?.spectrogram?.values?.length) {
      drawSpectrogram(ctx, waveform.spectrogram, waveform.start, waveform.duration, view, w, h);
    } else if (waveform && waveform.peaks && waveform.peaks.length > 0 && waveform.duration > 0) {
      const peaks = waveform.peaks;
      const n = peaks.length;
      const midY = h / 2;
      const ampH = h * 0.44;
      for (let i = 0; i < n; i++) {
        const bStart = waveform.start + (i / n) * waveform.duration;
        const bEnd = waveform.start + ((i + 1) / n) * waveform.duration;
        const bx0 = timeToX(bStart, w, view);
        const bx1 = timeToX(bEnd, w, view);
        if (bx1 < 0 || bx0 > w) continue;

        const [minV, maxV] = peaks[i];
        const rawScaledMin = minV * gain;
        const rawScaledMax = maxV * gain;
        const clipped = Math.abs(rawScaledMin) >= 1 || Math.abs(rawScaledMax) >= 1;
        const scaledMax = Math.max(-1, Math.min(1, rawScaledMax));
        const scaledMin = Math.max(-1, Math.min(1, rawScaledMin));
        const yTop = midY - scaledMax * ampH;
        const yBot = midY - scaledMin * ampH;
        const barH = Math.max(1, yBot - yTop);
        const barW = Math.max(1, bx1 - bx0 - 0.25);

        if (clipped) {
          ctx.fillStyle = '#ffb020';
          ctx.fillRect(bx0, yTop, barW, barH);
          ctx.fillStyle = '#ff4545';
          const capH = Math.min(barH, 3);
          if (rawScaledMax >= 1) ctx.fillRect(bx0, midY - ampH, barW, capH);
          if (rawScaledMin <= -1) ctx.fillRect(bx0, midY + ampH - capH, barW, capH);
        } else {
          ctx.fillStyle = '#c8c8d0';
          ctx.fillRect(bx0, yTop, barW, barH);
        }
      }
      if (gain > 1) {
        const refOffset = ampH / gain;
        ctx.save();
        ctx.strokeStyle = 'rgba(255, 229, 0, 0.55)';
        ctx.lineWidth = 1;
        ctx.setLineDash([4, 4]);
        for (const sign of [-1, 1]) {
          const ry = midY + sign * refOffset;
          ctx.beginPath();
          ctx.moveTo(0, ry);
          ctx.lineTo(w, ry);
          ctx.stroke();
        }
        ctx.setLineDash([]);
        ctx.restore();
      }
    }
    ctx.globalAlpha = 1;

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

      ctx.strokeStyle = spectrogram ? 'rgba(255,255,255,0.35)' : '#4a4a52';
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
        ctx.fillStyle = spectrogram ? '#ececec' : '#8d8d96';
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

    drawGainHud(ctx, w);

    // Hover crosshair & time/Hz tooltip
    if (hoverT !== null && hoverT >= view.start && hoverT <= viewEnd) {
      const px = timeToX(hoverT, w, view);
      ctx.strokeStyle = 'rgba(232,232,232,0.55)';
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(px, 0);
      ctx.lineTo(px, h);
      ctx.stroke();
      let label = `${hoverT.toFixed(3)}s`;
      if (spectrogram && hoverFreq !== null) {
        label += ` · ${Math.round(hoverFreq)} Hz`;
      }
      ctx.font = '11px "Roboto Mono", monospace';
      const tw = ctx.measureText(label).width + 8;
      const lx = Math.min(w - tw, Math.max(0, px + 4));
      ctx.fillStyle = 'rgba(0,0,0,0.75)';
      ctx.fillRect(lx, 2, tw, 15);
      ctx.fillStyle = '#e8e8e8';
      ctx.textAlign = 'left';
      ctx.fillText(label, lx + 4, 13);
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
    } else if (loading) {
      ctx.fillStyle = 'rgba(232,232,232,0.45)';
      ctx.textAlign = 'left';
      ctx.fillText('loading…', 8, 14);
    }
  }

  $effect(() => {
    void waveform;
    void loading;
    void fetchError;
    void gain;
    void spectrogram;
    void playhead;
    void clips;
    void selected;
    void selStart;
    void selEnd;
    void addStart;
    void addEnd;
    void activeView;
    void hoverEdge;
    void hoverT;
    void hoverFreq;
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

  function pointerCoords(e: PointerEvent): { x: number; y: number; h: number } {
    if (!canvas) return { x: 0, y: 0, h: 130 };
    const rect = canvas.getBoundingClientRect();
    return {
      x: Math.max(0, Math.min(rect.width, e.clientX - rect.left)),
      y: Math.max(0, Math.min(rect.height, e.clientY - rect.top)),
      h: Math.max(1, rect.height)
    };
  }

  function handlePointerDown(e: PointerEvent) {
    if (e.button !== 0 || !canvas || !corpusName || sourceId === null) return;
    const w = canvas.clientWidth;
    if (w <= 0) return;
    const { x } = pointerCoords(e);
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
    const { x, y, h } = pointerCoords(e);
    const t = xToTime(x, w, activeView);
    hoverT = t;
    const maxHz = waveform?.spectrogram?.max_hz || 8000;
    hoverFreq = Math.max(0, Math.min(maxHz, (1 - y / h) * maxHz));

    if (dragMode === null) {
      hoverEdge = hitTestEdge(x, w);
      return;
    }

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
    hoverT = null;
    hoverFreq = null;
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