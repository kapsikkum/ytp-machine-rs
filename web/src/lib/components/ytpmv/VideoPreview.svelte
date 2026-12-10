<script lang="ts">
  import { onDestroy } from 'svelte';
  import { SvelteMap } from 'svelte/reactivity';
  import { fetchSampleVideo } from '#lib/ytpmv/extraApi.ts';
  import {
    isOnChip,
    LAYOUTS,
    toneLabel,
    type MidiAnalysisExt,
    type Part
  } from '#lib/ytpmv/model.ts';

  let {
    parts,
    analysis,
    defaultVoice = '',
    chip = '',
    synth = false,
    layout = $bindable('classic'),
    fit = $bindable('contain'),
    center = $bindable(true),
    tileOrder = $bindable<string[]>([]),
    onselect,
    onedit
  }: {
    parts: Part[];
    analysis?: MidiAnalysisExt;
    defaultVoice?: string;
    chip?: string;
    synth?: boolean;
    layout?: string;
    fit?: string;
    center?: boolean;
    tileOrder?: string[];
    onselect?: (id: string) => void;
    onedit?: (editKey: string) => void;
  } = $props();

  let previewEl = $state<HTMLDivElement>();
  let statusMessage = $state('Drag tiles to arrange · Alt + ← / → moves the focused tile');
  let showThumbs = $state(false);

  // Cached sample video blob URLs keyed by part id + sample signature
  const thumbUrls = new SvelteMap<string, string>();
  const thumbKeys = new Map<string, string>();
  let thumbAbort: AbortController | null = null;

  function revokeAllThumbs() {
    for (const url of thumbUrls.values()) URL.revokeObjectURL(url);
    thumbUrls.clear();
    thumbKeys.clear();
  }

  onDestroy(() => {
    thumbAbort?.abort();
    revokeAllThumbs();
  });

  function partOnChip(p: Part): boolean {
    if (!analysis) return Boolean(synth || (p.tone && !['clean', 'voice'].includes(p.tone)));
    const pa = analysis.parts.find((x) => x.id === p.id);
    return isOnChip(analysis, pa, p, chip, synth);
  }

  function partLabel(p: Part): string {
    if (partOnChip(p)) {
      if (analysis) {
        const pa = analysis.parts.find((x) => x.id === p.id);
        return toneLabel(analysis, pa, p, chip, synth);
      }
      return p.tone || 'chip';
    }
    return p.text.trim() || p.name;
  }

  const normalizedOrder = $derived.by(() => {
    const ids = parts.map((p) => p.id);
    return [...new Set([...tileOrder, ...ids])].filter((id) => ids.includes(id));
  });

  let drag = $state<{
    id: string;
    pointerId: number;
    startX: number;
    startY: number;
    curX: number;
    curY: number;
    baseLeft: number;
    baseTop: number;
    moved: boolean;
    order: string[];
    button: HTMLElement;
  } | null>(null);

  const visibleParts = $derived.by(() => {
    let list = parts.filter((p) => p.visible && (partOnChip(p) || p.text.trim() !== ''));
    if (!list.length) list = parts.filter((p) => !p.mute).slice(0, 1);
    const activeOrder = drag?.order ?? normalizedOrder;
    return [...list].sort((a, b) => activeOrder.indexOf(a.id) - activeOrder.indexOf(b.id));
  });

  type Cell = [number, number, number, number];

  function gridCells(n: number, w = 1920, h = 1080, mode = layout): Cell[] {
    if (n <= 0) return [];
    const count = Math.max(1, n);
    if (mode === 'classic') {
      const cols = Math.ceil(Math.sqrt(count));
      const rows = Math.ceil(count / cols);
      const scale = Math.min(w / (cols * 16), h / (rows * 9));
      const tw = Math.max(1, Math.floor(16 * scale));
      const th = Math.max(1, Math.floor(9 * scale));
      const topOffset = center ? Math.floor((h - rows * th) / 2) : 0;
      return Array.from({ length: count }, (_, i) => {
        const r = Math.floor(i / cols);
        const columns = Math.min(cols, count - r * cols);
        const leftOffset = center ? Math.floor((w - columns * tw) / 2) : 0;
        return [leftOffset + (i % cols) * tw, topOffset + r * th, tw, th];
      });
    }
    if (mode === 'featured' && count > 1) {
      const split = Math.floor((w * 2) / 3);
      return [
        [0, 0, split, h],
        ...gridCells(count - 1, w - split, h, 'sidebar').map(([x, y, cw, ch]): Cell => [x + split, y, cw, ch])
      ];
    }
    const rows =
      mode === 'two-rows'
        ? Math.min(count, 2)
        : mode === 'two-columns'
          ? Math.ceil(count / 2)
          : mode === 'strips'
            ? 1
            : mode === 'sidebar'
              ? Math.min(count, Math.max(1, Math.round(Math.sqrt((count * h) / w))))
              : Math.ceil(count / Math.ceil(Math.sqrt(count)));
    const cells: Cell[] = [];
    for (let r = 0; r < rows; r++) {
      const columns = Math.floor(count / rows) + (r < count % rows ? 1 : 0);
      const y = Math.floor((r * h) / rows);
      const bottom = Math.floor(((r + 1) * h) / rows);
      for (let c = 0; c < columns; c++) {
        const x = Math.floor((c * w) / columns);
        cells.push([x, y, Math.floor(((c + 1) * w) / columns) - x, bottom - y]);
      }
    }
    return cells;
  }

  const cells = $derived(gridCells(visibleParts.length));

  // Optional sample <video> thumbnails inside tiles
  $effect(() => {
    thumbAbort?.abort();
    if (!showThumbs) return;
    const ac = new AbortController();
    thumbAbort = ac;
    for (const p of visibleParts) {
      if (partOnChip(p)) {
        const old = thumbUrls.get(p.id);
        if (old) {
          URL.revokeObjectURL(old);
          thumbUrls.delete(p.id);
          thumbKeys.delete(p.id);
        }
        continue;
      }
      const text = p.text.trim();
      const corpus = p.corpus || defaultVoice || '';
      const hit = p.isDrums && p.hit ? p.role.split(':')[1] || 'perc' : null;
      const key = `${corpus}|${text}|${p.take}|${hit ?? ''}`;
      if (!text || thumbKeys.get(p.id) === key) continue;
      void fetchSampleVideo({ text, take: p.take, corpus: corpus || undefined, hit }, ac.signal)
        .then((url) => {
          if (ac.signal.aborted) {
            URL.revokeObjectURL(url);
            return;
          }
          const prev = thumbUrls.get(p.id);
          if (prev) URL.revokeObjectURL(prev);
          thumbUrls.set(p.id, url);
          thumbKeys.set(p.id, key);
        })
        .catch(() => {
          /* ignore unavailable sample video thumbnail */
        });
    }
    return () => ac.abort();
  });

  function onTilePointerDown(e: PointerEvent, partId: string) {
    if (e.button !== 0) return;
    const button = e.currentTarget as HTMLElement;
    e.preventDefault();
    button.focus({ preventScroll: true });
    const rect = button.getBoundingClientRect();
    drag = {
      id: partId,
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      curX: e.clientX,
      curY: e.clientY,
      baseLeft: rect.left,
      baseTop: rect.top,
      moved: false,
      order: [...normalizedOrder],
      button
    };
    button.setPointerCapture?.(e.pointerId);
  }

  function onPreviewPointerMove(e: PointerEvent) {
    if (!drag || e.pointerId !== drag.pointerId || !previewEl) return;
    const dx = e.clientX - drag.startX;
    const dy = e.clientY - drag.startY;
    if (Math.hypot(dx, dy) < 6 && !drag.moved) return;
    drag.moved = true;
    drag.curX = e.clientX;
    drag.curY = e.clientY;

    const rect = previewEl.getBoundingClientRect();
    const x = ((e.clientX - rect.left) / rect.width) * 1920;
    const y = ((e.clientY - rect.top) / rect.height) * 1080;
    const targetIdx = cells.findIndex(([a, b, cw, ch]) => x >= a && x < a + cw && y >= b && y < b + ch);
    const targetId = visibleParts[targetIdx]?.id;
    if (targetId && targetId !== drag.id) {
      const next = [...drag.order];
      const from = next.indexOf(drag.id);
      const to = next.indexOf(targetId);
      if (from >= 0 && to >= 0) {
        next.splice(from, 1);
        next.splice(to, 0, drag.id);
        drag.order = next;
      }
    }
  }

  function finishDrag(e: PointerEvent, cancel = false) {
    if (!drag || e.pointerId !== drag.pointerId) return;
    const current = drag;
    drag = null;
    if (current.button.hasPointerCapture?.(e.pointerId)) current.button.releasePointerCapture(e.pointerId);
    if (current.moved && !cancel) {
      tileOrder = [...current.order];
      statusMessage = 'Tile order saved · used in the rendered video';
      onedit?.('tile_order');
    } else if (!current.moved && !cancel) {
      onselect?.(current.id);
    }
  }

  function onTileKeyDown(e: KeyboardEvent, partId: string) {
    if (e.altKey && (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) {
      e.preventDefault();
      const visIds = visibleParts.map((p) => p.id);
      const visIdx = visIds.indexOf(partId);
      const nextVisIdx = Math.max(0, Math.min(visIds.length - 1, visIdx + (e.key === 'ArrowLeft' ? -1 : 1)));
      if (visIdx < 0 || nextVisIdx === visIdx) return;
      const swapWith = visIds[nextVisIdx];
      const next = [...normalizedOrder];
      const from = next.indexOf(partId);
      const to = next.indexOf(swapWith);
      if (from >= 0 && to >= 0) {
        next.splice(from, 1);
        next.splice(to, 0, partId);
        tileOrder = next;
        statusMessage = 'Tile order saved · used in the rendered video';
        onedit?.('tile_order');
      }
    } else if (e.key === 'Enter') {
      onselect?.(partId);
    }
  }

  function dragTransform(pId: string, cell: Cell): string | undefined {
    if (!drag || drag.id !== pId || !drag.moved || !previewEl) return undefined;
    const rect = previewEl.getBoundingClientRect();
    const curLeft = (cell[0] / 1920) * rect.width + rect.left;
    const curTop = (cell[1] / 1080) * rect.height + rect.top;
    const dx = drag.curX - drag.startX;
    const dy = drag.curY - drag.startY;
    return `translate(${dx + drag.baseLeft - curLeft}px, ${dy + drag.baseTop - curTop}px) scale(1.025)`;
  }
</script>

<div class="panel-video">
  <div class="heading">
    <div class="title-wrap">
      <b>Video composition</b>
      <span>16:9 · {layout === 'classic' ? 'equal tiles · ' : ''}{fit === 'contain' ? 'whole clips' : 'cropped to fill'}</span>
    </div>
    <div class="controls">
      <label>
        Grid
        <select bind:value={layout} aria-label="Video grid preset" onchange={() => onedit?.('layout')}>
          {#each LAYOUTS as [id, label] (id)}<option value={id}>{label}</option>{/each}
        </select>
      </label>
      <label>
        Framing
        <select
          bind:value={fit}
          aria-label="Media framing"
          title="Fit shows the whole clip, centered with black bars where needed. Fill crops the edges to cover its tile."
          onchange={() => onedit?.('media_fit')}
        >
          <option value="contain">Fit whole clip</option>
          <option value="cover">Fill tile (crop)</option>
        </select>
      </label>
      {#if layout === 'classic'}
        <label title="Center the classic grid and incomplete rows. Turn off to align them top-left.">
          <input type="checkbox" bind:checked={center} onchange={() => onedit?.('center_tiles')} /> Center tiles
        </label>
      {/if}
      <label title="Fetch sample clip frames to preview inside voice tiles">
        <input type="checkbox" bind:checked={showThumbs} /> Sample thumbnails
      </label>
    </div>
  </div>

  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    bind:this={previewEl}
    class="preview"
    data-media-fit={fit}
    onpointermove={onPreviewPointerMove}
    onpointerup={(e) => finishDrag(e)}
    onpointercancel={(e) => finishDrag(e, true)}
  >
    {#each visibleParts as p, i (p.id)}
      {@const b = cells[i]}
      {@const thumb = showThumbs && !partOnChip(p) ? thumbUrls.get(p.id) : undefined}
      {#if b}
        <button
          type="button"
          class="tile"
          class:dragging={drag?.id === p.id && drag.moved}
          class:has-video={Boolean(thumb)}
          aria-label="Tile {i + 1}: {p.instrument || p.name}. Drag to rearrange."
          style:left="{(b[0] / 1920) * 100}%"
          style:top="{(b[1] / 1080) * 100}%"
          style:width="{(b[2] / 1920) * 100}%"
          style:height="{(b[3] / 1080) * 100}%"
          style:transform={dragTransform(p.id, b)}
          onpointerdown={(e) => onTilePointerDown(e, p.id)}
          onkeydown={(e) => onTileKeyDown(e, p.id)}
        >
          {#if thumb}
            <video
              src={thumb}
              muted
              playsinline
              preload="metadata"
              aria-hidden="true"
              onloadedmetadata={(e) => {
                const v = e.currentTarget;
                if (Number.isFinite(v.duration) && v.duration > 0) v.currentTime = Math.min(0.05, v.duration / 2);
              }}
            ></video>
          {/if}
          <small>⠿ {i + 1}</small>
          <b>{partLabel(p)}</b>
          <span>{p.instrument || p.name}</span>
        </button>
      {/if}
    {:else}
      <div class="empty">Load a song to see its tiles.</div>
    {/each}
  </div>

  <p class="status" role="status">{statusMessage}</p>
</div>

<style>
  .panel-video { padding: 1rem; }
  .heading { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: .5rem; color: var(--muted); font-size: .72rem; margin-bottom: .6rem; }
  .title-wrap { display: flex; align-items: baseline; gap: .6rem; flex-wrap: wrap; }
  .heading b { font-weight: 500; color: var(--text); }
  .controls { display: flex; align-items: center; flex-wrap: wrap; gap: .6rem 1rem; }
  .controls label { display: flex; align-items: center; gap: .45rem; }
  .controls select { font-size: .72rem; }
  .preview { aspect-ratio: 16 / 9; width: min(100%, 1000px); margin: auto; background: var(--bg); position: relative; border: 1px solid var(--line-2); }
  .tile {
    position: absolute; container-type: size; display: flex; flex-direction: column;
    gap: clamp(1px, 3cqh, 6px); padding: clamp(2px, 4cqh, 8px) clamp(3px, 4cqw, 10px);
    border: 1px solid var(--bg); border-radius: 0; background: var(--raised);
    overflow: hidden; touch-action: none; align-items: center; justify-content: center; cursor: grab;
    transition: left .22s var(--ease), top .22s var(--ease), width .22s var(--ease), height .22s var(--ease), box-shadow .2s;
  }
  .tile.has-video { background: #000; }
  .tile video { position: absolute; inset: 0; width: 100%; height: 100%; object-fit: contain; opacity: .48; pointer-events: none; }
  .preview[data-media-fit='cover'] .tile video { object-fit: cover; }
  .tile b {
    position: relative; z-index: 1; max-width: 100%; font-size: clamp(.52rem, 18cqmin, 1.35rem);
    line-height: 1.15; font-weight: 500; color: var(--yellow);
    overflow: hidden; text-overflow: ellipsis; white-space: nowrap; word-break: normal; overflow-wrap: normal;
    text-shadow: 0 1px 4px #000; pointer-events: none;
  }
  .tile span {
    position: relative; z-index: 1; max-width: 100%; font-size: clamp(.45rem, 11cqmin, .7rem);
    line-height: 1.1; color: var(--muted);
    overflow: hidden; text-overflow: ellipsis; white-space: nowrap; word-break: normal; overflow-wrap: normal;
    text-shadow: 0 1px 4px #000; pointer-events: none;
  }
  .tile small {
    position: absolute; z-index: 1; top: clamp(2px, 4cqh, 6px); left: clamp(3px, 4cqw, 8px);
    font-size: clamp(.42rem, 9cqmin, .62rem); line-height: 1; color: var(--muted);
    text-shadow: 0 1px 4px #000; pointer-events: none;
  }
  .tile.dragging { z-index: 3; opacity: .88; cursor: grabbing; box-shadow: 0 8px 30px #0008; border-color: var(--yellow); transition: box-shadow .2s; }
  .empty { margin: auto; color: var(--muted); font-size: .75rem; padding: 1rem; }
  .status { color: var(--muted); font-size: .66rem; margin: .7rem 0; }
  @media (prefers-reduced-motion: reduce) { .tile { transition: none; } }
</style>
