<script lang="ts">
  import { clock, type Clip, type Track } from '#lib/timeline.ts';

  type ClipAction = 'split' | 'duplicate' | 'copy-fx' | 'paste-fx' | 'ripple-delete' | 'delete';
  type TrackWithVol = Track & { volume?: number };

  // The multi-track arrangement view, in the Vegas / Movie Maker manner: pinned
  // track heads on the left, a ruler on top, one lane per track. Styled after
  // the YTPMV workbench (ytpmv-workbench.css) so both pages look the same.
  let {
    tracks,
    duration,
    selected = null,
    selectedClip = null,
    selectedClips = [],
    playhead = $bindable(0),
    playing = false,
    trackVolumes,
    canPasteFx = false,
    onselect,
    onselectclip,
    onclipmove,
    onclipmoveend,
    onclipretrack,
    onflag,
    onvolumechange,
    onclipaction,
    onfiledrop,
    empty = 'No tracks yet.'
  }: {
    tracks: Track[];
    duration: number;
    selected?: string | null;
    selectedClip?: string | null;
    selectedClips?: string[];
    playhead?: number;
    playing?: boolean;
    trackVolumes?: Record<string, number>;
    canPasteFx?: boolean;
    onselect?: (id: string) => void;
    onselectclip?: (track: string, clip: string, shiftKey?: boolean) => void;
    /** A drag or trim, already clamped: new start and length, seconds. */
    onclipmove?: (track: string, clip: string, start: number, length: number) => void;
    /** A drag that actually moved has ended: one snapshot for the whole drag. */
    onclipmoveend?: (track: string, clip: string, targetTrackId?: string) => void;
    /** Clip moved vertically onto another compatible track. */
    onclipretrack?: (fromTrackId: string, clipId: string, toTrackId: string, start: number) => void;
    onflag?: (id: string, flag: 'mute' | 'solo') => void;
    onvolumechange?: (trackId: string, volume: number) => void;
    onclipaction?: (action: ClipAction, trackId: string, clipId: string) => void;
    onfiledrop?: (files: FileList, trackId: string, time: number) => void;
    empty?: string;
  } = $props();

  let pps = $state(60); // pixels per second
  let lanes = $state<HTMLDivElement>();
  let viewWidth = $state(800);
  let headWidth = $state(220);
  let scrolled = $state(0);
  let snap = $state(true);
  let follow = $state(false);
  let snapLine = $state<number | null>(null);
  let dropTrackId = $state<string | null>(null);
  let fileDropTrackId = $state<string | null>(null);
  let dragHud = $state<{ x: number; y: number; start: number; end: number; length: number } | null>(null);
  let ctxMenu = $state<{ x: number; y: number; trackId: string; clipId: string } | null>(null);

  const MIN_PPS = 10;
  const MAX_PPS = 240;
  const SNAP_PX = 8;

  const width = $derived(Math.max(duration * pps, Math.max(120, viewWidth - headWidth)));
  const step = $derived.by(() => {
    const target = 90 / pps; // seconds per ~90px
    return [0.25, 0.5, 1, 2, 5, 10, 15, 30, 60, 120, 300].find((s) => s >= target) ?? 600;
  });
  const ticks = $derived(Array.from({ length: Math.floor(width / pps / step) + 1 }, (_, i) => i * step));

  // Follow playhead while playing (or whenever follow is enabled and playhead moves out of view).
  $effect(() => {
    const t = playhead;
    if (!follow || !lanes) return;
    const laneView = Math.max(60, viewWidth - headWidth);
    const px = t * pps;
    if (px < scrolled + 16 || px > scrolled + laneView - 24) {
      const target = playing ? Math.max(0, px - laneView * 0.2) : Math.max(0, px - laneView * 0.5);
      lanes.scrollLeft = target;
      scrolled = lanes.scrollLeft;
    }
  });

  function isClipSelected(trackId: string, clipId: string): boolean {
    return selectedClip === clipId || selectedClips.includes(`${trackId}:${clipId}`);
  }

  function trackVolume(t: Track): number {
    const tv = (t as TrackWithVol).volume;
    if (typeof tv === 'number' && Number.isFinite(tv)) return tv;
    const mv = trackVolumes?.[t.id];
    if (typeof mv === 'number' && Number.isFinite(mv)) return mv;
    return 1;
  }

  function fitAll() {
    const avail = Math.max(120, viewWidth - headWidth - 16);
    const dur = Math.max(1, duration);
    pps = clamp(Math.round((avail / dur) * 10) / 10, MIN_PPS, MAX_PPS);
    if (lanes) {
      lanes.scrollLeft = 0;
      scrolled = 0;
    }
  }

  function onWheel(e: WheelEvent) {
    if (!lanes) return;
    if (e.ctrlKey || e.metaKey) {
      e.preventDefault();
      const rect = lanes.getBoundingClientRect();
      const pointerInLane = Math.max(0, e.clientX - rect.left - headWidth);
      const anchorTime = (lanes.scrollLeft + pointerInLane) / pps;
      const factor = e.deltaY < 0 ? 1.15 : 1 / 1.15;
      const nextPps = clamp(Math.round(pps * factor * 10) / 10, MIN_PPS, MAX_PPS);
      if (nextPps === pps) return;
      pps = nextPps;
      const nextScroll = Math.max(0, anchorTime * nextPps - pointerInLane);
      requestAnimationFrame(() => {
        if (lanes) {
          lanes.scrollLeft = nextScroll;
          scrolled = lanes.scrollLeft;
        }
      });
    } else if (e.shiftKey) {
      e.preventDefault();
      const delta = Math.abs(e.deltaY) >= Math.abs(e.deltaX) ? e.deltaY : e.deltaX;
      lanes.scrollLeft += delta;
      scrolled = lanes.scrollLeft;
    }
  }

  // A long song is thousands of clips: draw the ones in (or near) the visible stretch.
  function inView(clips: Clip[] | undefined): Clip[] {
    if (!clips || clips.length < 200) return clips ?? [];
    const lo = (scrolled - headWidth) / pps - 2;
    const hi = (scrolled + viewWidth - headWidth) / pps + 2;
    return clips.filter((c) => c.start + c.length >= lo && c.start <= hi);
  }

  function seekAtClientX(el: HTMLElement, clientX: number) {
    const x = clientX - el.getBoundingClientRect().left;
    playhead = Math.min(duration, Math.max(0, x / pps));
  }

  function seek(e: PointerEvent) {
    if (e.button !== 0) return;
    closeContextMenu();
    seekAtClientX(e.currentTarget as HTMLElement, e.clientX);
  }

  // Ruler scrubbing (both clicking anywhere on .time and dragging the yellow handle).
  let scrubbing = false;
  let scrubEl: HTMLElement | null = null;

  function startScrub(e: PointerEvent, timeEl?: HTMLElement) {
    if (e.button !== 0) return;
    e.stopPropagation();
    closeContextMenu();
    const target = timeEl ?? (e.currentTarget as HTMLElement);
    scrubbing = true;
    scrubEl = target;
    (e.currentTarget as HTMLElement).setPointerCapture?.(e.pointerId);
    seekAtClientX(target, e.clientX);
  }

  function moveScrub(e: PointerEvent) {
    if (!scrubbing || !scrubEl) return;
    seekAtClientX(scrubEl, e.clientX);
  }

  function endScrub(e: PointerEvent) {
    if (!scrubbing) return;
    const el = e.currentTarget as HTMLElement;
    if (el.hasPointerCapture?.(e.pointerId)) el.releasePointerCapture(e.pointerId);
    scrubbing = false;
    scrubEl = null;
  }

  // Dragging a clip: the body moves it, either edge trims it. The page is told
  // one clean start/length per movement; the clamp here keeps the clip at least
  // MIN long, inside the project, and inside its own gap on the track (the
  // server rejects overlapping clips on one track).
  const MIN = 0.05;

  let drag: {
    mode: 'move' | 'in' | 'out';
    track: Track;
    clip: string;
    start: number;
    length: number;
    x: number;
    lastStart: number;
  } | null = null;
  let moved = false;
  let swallow = false;
  let sent = '';

  const clamp = (v: number, lo: number, hi: number) => Math.min(Math.max(v, lo), hi);
  const round = (v: number) => Math.round(v * 1000) / 1000;

  // Room on the track around where the clip was, between its neighbours.
  function room(track: Track, id: string, start: number, end: number): { lo: number; hi: number } {
    if (track.allowOverlap) return { lo: 0, hi: Math.max(duration, end) + 10 };
    let lo = 0;
    // The ruler grows with the project, so the last clip may still extend.
    let hi = Math.max(duration, end);
    for (const o of track.clips ?? []) {
      if (o.id === id) continue;
      const oEnd = o.start + o.length;
      if (oEnd <= start + 1e-9) lo = Math.max(lo, oEnd);
      else if (o.start >= end - 1e-9) hi = Math.min(hi, o.start);
    }
    lo = Math.max(0, lo);
    return { lo, hi: Math.max(lo, hi) };
  }

  function snapTargets(excludeClipId: string): number[] {
    const pts: number[] = [0, playhead];
    for (const t of ticks) pts.push(t);
    for (const tr of tracks) {
      for (const c of tr.clips ?? []) {
        if (c.id === excludeClipId) continue;
        pts.push(c.start, c.start + c.length);
      }
    }
    return pts;
  }

  function findSnap(candidate: number, targets: number[]): { value: number; guide: number } | null {
    const thresh = SNAP_PX / pps;
    let bestDiff = thresh;
    let best: number | null = null;
    for (const pt of targets) {
      const diff = Math.abs(candidate - pt);
      if (diff <= bestDiff) {
        bestDiff = diff;
        best = pt;
      }
    }
    return best === null ? null : { value: best, guide: best };
  }

  function compatibleTrack(from: Track, to: Track): boolean {
    if (from.id === to.id) return false;
    return from.kind === to.kind;
  }

  function detectHoveredTrack(clientX: number, clientY: number, fromTrack: Track): string | null {
    const els = document.elementsFromPoint(clientX, clientY);
    for (const el of els) {
      const id = (el as HTMLElement).dataset?.trackId;
      if (id) {
        const target = tracks.find((t) => t.id === id);
        if (target && compatibleTrack(fromTrack, target)) return target.id;
        return null;
      }
    }
    return null;
  }

  function begin(e: PointerEvent, track: Track, clip: Clip) {
    if (e.button !== 0) return;
    closeContextMenu();
    onselect?.(track.id);
    onselectclip?.(track.id, clip.id, e.shiftKey);
    if (!onclipmove) return;
    const el = e.currentTarget as HTMLElement;
    const rect = el.getBoundingClientRect();
    const edge = Math.min(10, rect.width / 3);
    const off = e.clientX - rect.left;
    const mode = off <= edge ? 'in' : off >= rect.width - edge ? 'out' : 'move';
    drag = { mode, track, clip: clip.id, start: clip.start, length: clip.length, x: e.clientX, lastStart: clip.start };
    moved = false;
    sent = '';
    snapLine = null;
    dropTrackId = null;
    el.setPointerCapture?.(e.pointerId);
  }

  function move(e: PointerEvent) {
    if (!drag || !onclipmove) return;
    if (!moved && Math.abs(e.clientX - drag.x) < 3) return; // a click, not a drag
    moved = true;
    const { track, clip, start, length, mode } = drag;
    const end = start + length;
    const { lo, hi } = room(track, clip, start, end);
    const dx = (e.clientX - drag.x) / pps;
    const useSnap = snap && !e.altKey;
    const targets = useSnap ? snapTargets(clip) : [];

    let s = start;
    let l = length;
    let guide: number | null = null;

    if (mode === 'move') {
      let rawStart = start + dx;
      if (useSnap) {
        const snapL = findSnap(rawStart, targets);
        const snapR = findSnap(rawStart + length, targets);
        const diffL = snapL ? Math.abs(rawStart - snapL.value) : Infinity;
        const diffR = snapR ? Math.abs(rawStart + length - snapR.value) : Infinity;
        if (snapL && diffL <= diffR) {
          rawStart = snapL.value;
          guide = snapL.guide;
        } else if (snapR) {
          rawStart = snapR.value - length;
          guide = snapR.guide;
        }
      }
      s = clamp(round(rawStart), lo, Math.max(lo, hi - length));
      dropTrackId = detectHoveredTrack(e.clientX, e.clientY, track);
    } else if (mode === 'in') {
      let rawStart = start + dx;
      if (useSnap) {
        const hit = findSnap(rawStart, targets);
        if (hit) {
          rawStart = hit.value;
          guide = hit.guide;
        }
      }
      s = clamp(round(rawStart), lo, Math.max(lo, end - MIN));
      l = round(end - s);
      dropTrackId = null;
    } else {
      let rawEnd = end + dx;
      if (useSnap) {
        const hit = findSnap(rawEnd, targets);
        if (hit) {
          rawEnd = hit.value;
          guide = hit.guide;
        }
      }
      l = clamp(round(rawEnd - start), MIN, hi - start);
      dropTrackId = null;
    }

    snapLine = guide;
    drag.lastStart = s;
    dragHud = { x: e.clientX, y: e.clientY, start: s, end: round(s + l), length: l };

    const key = `${s}/${l}`;
    if (key === sent) return;
    sent = key;
    onclipmove(track.id, clip, s, l);
  }

  // Bound to both pointerup and pointercancel, so a cancelled gesture still
  // reports its end.
  function end(e: PointerEvent) {
    const el = e.currentTarget as HTMLElement;
    if (el.hasPointerCapture?.(e.pointerId)) el.releasePointerCapture(e.pointerId);
    // Only a drag that moved ends with a signal; a plain click stays silent.
    const done = moved ? drag : null;
    const targetTrack = dropTrackId;
    swallow = moved;
    moved = false;
    drag = null;
    snapLine = null;
    dropTrackId = null;
    dragHud = null;
    if (done) {
      if (targetTrack && targetTrack !== done.track.id) {
        onclipretrack?.(done.track.id, done.clip, targetTrack, done.lastStart);
        onclipmoveend?.(done.track.id, done.clip, targetTrack);
      } else {
        onclipmoveend?.(done.track.id, done.clip);
      }
    }
  }

  function openContextMenu(e: MouseEvent, track: Track, clip: Clip) {
    if (!onclipaction) return;
    e.preventDefault();
    e.stopPropagation();
    onselect?.(track.id);
    if (!isClipSelected(track.id, clip.id)) onselectclip?.(track.id, clip.id, false);
    const x = Math.min(e.clientX, Math.max(8, window.innerWidth - 190));
    const y = Math.min(e.clientY, Math.max(8, window.innerHeight - 220));
    ctxMenu = { x, y, trackId: track.id, clipId: clip.id };
  }

  function closeContextMenu() {
    ctxMenu = null;
  }

  function runClipAction(action: ClipAction) {
    if (!ctxMenu) return;
    const { trackId, clipId } = ctxMenu;
    ctxMenu = null;
    onclipaction?.(action, trackId, clipId);
  }

  function handleDragOver(e: DragEvent, trackId: string) {
    if (!onfiledrop) return;
    if (!e.dataTransfer?.types?.includes('Files')) return;
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = 'copy';
    fileDropTrackId = trackId;
  }

  function handleDragLeave(e: DragEvent, trackId: string) {
    const el = e.currentTarget as HTMLElement;
    if (e.relatedTarget instanceof Node && el.contains(e.relatedTarget)) return;
    if (fileDropTrackId === trackId) fileDropTrackId = null;
  }

  function handleDrop(e: DragEvent, trackId: string) {
    if (!onfiledrop) return;
    const files = e.dataTransfer?.files;
    fileDropTrackId = null;
    if (!files || files.length === 0) return;
    e.preventDefault();
    const el = e.currentTarget as HTMLElement;
    const x = e.clientX - el.getBoundingClientRect().left;
    const time = Math.max(0, round(x / pps));
    onfiledrop(files, trackId, time);
  }
</script>

<svelte:window
  onpointerdown={() => { if (ctxMenu) closeContextMenu(); }}
  onkeydown={(e) => { if (e.key === 'Escape' && ctxMenu) closeContextMenu(); }}
/>

<div class="timeline" class:draggable={!!onclipmove}>
  <div class="toolbar">
    <div class="actions">
      <label class="zoom">zoom
        <input type="range" min={MIN_PPS} max={MAX_PPS} step="5" bind:value={pps} aria-label="Timeline zoom" />
        <output>{Math.round(pps)} px/s</output>
      </label>
      <button type="button" class="tool-btn" onclick={fitAll} title="Fit entire project in view">Fit all</button>
      <button
        type="button"
        class="tool-btn"
        class:active={snap}
        aria-pressed={snap}
        onclick={() => (snap = !snap)}
        title="Magnetic snapping (hold Alt to bypass)"
      >Snap</button>
      <button
        type="button"
        class="tool-btn"
        class:active={follow}
        aria-pressed={follow}
        onclick={() => (follow = !follow)}
        title="Auto-scroll timeline to follow playhead"
      >Follow</button>
    </div>
    <div class="readout"><span class="pos">{clock(playhead)}</span><span>{tracks.length} track{tracks.length === 1 ? '' : 's'}</span></div>
  </div>

  <div
    class="lanes"
    bind:this={lanes}
    bind:clientWidth={viewWidth}
    onscroll={() => { scrolled = lanes?.scrollLeft ?? 0; closeContextMenu(); }}
    onwheel={onWheel}
    role="group"
    aria-label="Arrangement"
  >
    <div
      class="content"
      style:width="calc(var(--head-w) + {width}px)"
      style:--cursor-px="{playhead * pps}px"
    >
      <div class="ruler">
        <span class="corner" bind:clientWidth={headWidth}>tracks</span>
        <div
          class="time"
          role="slider"
          tabindex="0"
          aria-label="Playhead"
          aria-valuemin="0"
          aria-valuemax={duration}
          aria-valuenow={playhead}
          onpointerdown={(e) => startScrub(e, e.currentTarget as HTMLElement)}
          onpointermove={moveScrub}
          onpointerup={endScrub}
          onpointercancel={endScrub}
          onkeydown={(e) => {
            if (e.key === 'ArrowRight') playhead = Math.min(duration, playhead + 0.5);
            if (e.key === 'ArrowLeft') playhead = Math.max(0, playhead - 0.5);
          }}
        >
          <span class="ticks">
            {#each ticks as t (t)}<span style:left="{t * pps}px">{clock(t).replace(/\.00$/, '')}</span>{/each}
          </span>
          <div
            class="playhead-handle"
            role="presentation"
            style:left="{playhead * pps}px"
            title="Drag playhead ({clock(playhead)})"
            onpointerdown={(e) => startScrub(e, (e.currentTarget as HTMLElement).parentElement as HTMLElement)}
            onpointermove={moveScrub}
            onpointerup={endScrub}
            onpointercancel={endScrub}
          ></div>
        </div>
      </div>

      {#each tracks as t (t.id)}
        {@const vol = trackVolume(t)}
        <div
          class="track {t.kind}"
          class:selected={selected === t.id}
          class:muted={t.mute}
          class:solo={t.solo}
          class:drop-target={dropTrackId === t.id}
          class:file-drop={fileDropTrackId === t.id}
          data-track-id={t.id}
          style:--track-color={t.color}
        >
          <div class="head">
            <button class="name" type="button" onclick={() => onselect?.(t.id)} aria-pressed={selected === t.id}>
              <b>{t.name}</b>
              {#if t.sub}<small>{t.sub}</small>{/if}
            </button>
            <div class="switches">
              <button type="button" title="Mute" aria-pressed={!!t.mute} onclick={() => onflag?.(t.id, 'mute')}>M</button>
              <button type="button" title="Solo" aria-pressed={!!t.solo} data-flag="solo" onclick={() => onflag?.(t.id, 'solo')}>S</button>
            </div>
            <div class="meta-row">
              <span class="kind">{t.kind}</span>
              {#if onvolumechange}
                <label class="vol" title="Track volume: {Math.round(vol * 100)}%">
                  <input
                    type="range"
                    min="0"
                    max="2"
                    step="0.05"
                    value={vol}
                    aria-label="Volume for {t.name}"
                    onpointerdown={(e) => e.stopPropagation()}
                    oninput={(e) => onvolumechange?.(t.id, Number(e.currentTarget.value))}
                  />
                  <span>{Math.round(vol * 100)}%</span>
                </label>
              {/if}
            </div>
          </div>
          <div
            class="region"
            data-track-id={t.id}
            role="presentation"
            onpointerdown={seek}
            ondragover={(e) => handleDragOver(e, t.id)}
            ondragleave={(e) => handleDragLeave(e, t.id)}
            ondrop={(e) => handleDrop(e, t.id)}
          >
            {#each inView(t.clips) as c (c.id)}
              {@const active = isClipSelected(t.id, c.id)}
              <button
                type="button"
                class="clip"
                class:selected={active}
                style:left="{c.start * pps}px"
                style:width="{Math.max(6, c.length * pps)}px"
                title={c.label}
                aria-pressed={active}
                onpointerdown={(e) => { e.stopPropagation(); begin(e, t, c); }}
                onpointermove={move}
                onpointerup={end}
                onpointercancel={end}
                oncontextmenu={(e) => openContextMenu(e, t, c)}
                onclick={(e) => {
                  if (swallow) { swallow = false; return; }
                  onselect?.(t.id);
                  onselectclip?.(t.id, c.id, e.shiftKey);
                }}
              >{c.label}</button>
            {/each}
            {#if t.notes?.length}
              <svg viewBox="0 0 {width} 100" preserveAspectRatio="none" aria-hidden="true">
                {#each t.notes as n, i (i)}
                  <rect x={n.t * pps} y={92 - n.p * 84} width={Math.max(2, n.d * pps)} height="8" />
                {/each}
              </svg>
            {/if}
          </div>
        </div>
      {:else}
        <div class="none">{empty}</div>
      {/each}

      {#if snapLine !== null}
        <div class="snap-guide" style:left="calc(var(--head-w) + {snapLine * pps}px)"></div>
      {/if}
      <div class="cursor"></div>
    </div>
  </div>

  {#if dragHud}
    <div class="drag-hud" style:left="{dragHud.x + 12}px" style:top="{Math.max(8, dragHud.y - 42)}px" role="status">
      <span>{clock(dragHud.start)}</span>
      <span>–</span>
      <span>{clock(dragHud.end)}</span>
      <em>({dragHud.length.toFixed(2)}s)</em>
    </div>
  {/if}

  {#if ctxMenu}
    <div
      class="ctx-menu"
      style:left="{ctxMenu.x}px"
      style:top="{ctxMenu.y}px"
      role="menu"
      tabindex="-1"
      onpointerdown={(e) => e.stopPropagation()}
    >
      <button type="button" role="menuitem" onclick={() => runClipAction('split')}>Split at playhead</button>
      <button type="button" role="menuitem" onclick={() => runClipAction('duplicate')}>Duplicate</button>
      <hr />
      <button type="button" role="menuitem" onclick={() => runClipAction('copy-fx')}>Copy effects</button>
      <button type="button" role="menuitem" disabled={!canPasteFx} onclick={() => runClipAction('paste-fx')}>Paste effects</button>
      <hr />
      <button type="button" role="menuitem" onclick={() => runClipAction('ripple-delete')}>Ripple delete</button>
      <button type="button" role="menuitem" class="danger" onclick={() => runClipAction('delete')}>Delete</button>
    </div>
  {/if}
</div>

<style>
  .timeline { --head-w: clamp(170px, 22vw, 270px); background: var(--surface); border: 1px solid var(--line); }
  .toolbar { display: flex; justify-content: space-between; align-items: center; flex-wrap: wrap; gap: .4rem 1rem; padding: .5rem .7rem; border-bottom: 1px solid var(--line-2); }
  .actions { display: flex; align-items: center; gap: .35rem; flex-wrap: wrap; }
  .zoom { display: flex; align-items: center; gap: .35rem; font-size: .65rem; color: var(--muted); }
  .zoom input { width: 90px; min-width: 0; }
  .zoom output { font-size: .64rem; color: var(--muted); min-width: 3.7rem; }
  .tool-btn { font-size: .65rem; padding: .2rem .48rem; min-height: 24px; border-radius: 3px; color: var(--muted); }
  .tool-btn.active { color: var(--yellow); border-color: var(--yellow); }
  .readout { display: flex; gap: .8rem; flex-wrap: wrap; align-items: center; font-size: .65rem; color: var(--muted); }
  .pos { color: var(--yellow); font-variant-numeric: tabular-nums; min-width: 5.5rem; }

  .lanes {
    --track-height: 78px; width: 100%; max-height: clamp(240px, 48vh, 560px); overflow: auto; overscroll-behavior: contain;
    scrollbar-gutter: stable; position: relative; min-height: 130px; resize: vertical;
  }
  .content { position: relative; min-width: 100%; isolation: isolate; }

  .ruler, .track { display: grid; grid-template-columns: var(--head-w) minmax(0, 1fr); border-bottom: 1px solid var(--line-2); }
  .ruler { position: sticky; top: 0; z-index: 10; background: var(--raised); height: 31px; font-size: .66rem; color: var(--muted); }
  .corner { position: sticky; left: 0; z-index: 12; padding: .45rem .75rem; background: var(--raised); border-right: 1px solid var(--line-2); }
  .time { position: relative; overflow: visible; cursor: crosshair; touch-action: none; background: var(--raised); }
  .ticks { display: block; position: absolute; inset: 0; pointer-events: none; overflow: hidden; }
  .ticks > span { position: absolute; top: 0; height: 100%; padding: 6px 4px; border-left: 1px solid var(--line-2); white-space: nowrap; }

  .playhead-handle {
    position: absolute; bottom: 0; transform: translateX(-50%); width: 14px; height: 14px;
    cursor: ew-resize; z-index: 13; touch-action: none;
  }
  .playhead-handle::before {
    content: ''; position: absolute; left: 1px; bottom: 0; width: 0; height: 0;
    border-left: 6px solid transparent; border-right: 6px solid transparent; border-top: 10px solid var(--yellow);
    filter: drop-shadow(0 1px 2px rgba(0, 0, 0, .6));
  }
  .playhead-handle:hover::before { border-top-color: var(--yellow-2, #fff176); }

  .track { height: var(--track-height); min-height: var(--track-height); }
  .head {
    position: sticky; left: 0; z-index: 9; height: var(--track-height); min-width: 0; overflow: hidden;
    display: grid; grid-template-columns: minmax(0, 1fr) auto; grid-template-areas: 'name switches' 'meta meta';
    gap: .25rem .45rem; padding: .35rem .55rem; align-content: center;
    border-left: 3px solid var(--track-color); border-right: 1px solid var(--line-2); background: var(--surface);
  }
  .track.selected .head { background: var(--raised); }
  .name {
    grid-area: name; display: flex; flex-direction: column; gap: .12rem; min-width: 0; overflow: hidden; color: var(--text);
    text-align: left; padding: 0; border: 0; border-radius: 0; background: transparent; white-space: normal; align-items: flex-start;
  }
  .name:hover:not(:disabled) { background: transparent; }
  .name b { font-size: .74rem; font-weight: 500; display: block; width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .name small { color: var(--muted); font-size: .64rem; display: block; width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .track.selected .name b { color: var(--yellow); }
  .switches { grid-area: switches; display: flex; gap: .2rem; }
  .switches button { min-width: 22px; font-size: .65rem; padding: .15rem .2rem; min-height: 24px; border-radius: 3px; }
  .switches button[aria-pressed='true'] { color: var(--yellow); border-color: var(--yellow); }
  .track.solo .switches button[data-flag='solo'] { color: var(--green); border-color: var(--green); }
  .meta-row { grid-area: meta; display: flex; align-items: center; justify-content: space-between; gap: .4rem; min-width: 0; }
  .kind { color: var(--track-color); font-size: .6rem; letter-spacing: 1.2px; text-transform: uppercase; flex-shrink: 0; }
  .vol { display: inline-flex; align-items: center; gap: .25rem; min-width: 0; flex: 1; max-width: 110px; font-size: .58rem; color: var(--muted); font-variant-numeric: tabular-nums; }
  .vol input { width: 100%; min-width: 44px; height: 12px; accent-color: var(--track-color); cursor: pointer; }
  .vol span { flex-shrink: 0; min-width: 2.2rem; text-align: right; }

  .region {
    --grid-line: var(--line); position: relative; min-width: 0; margin: 0; overflow: hidden; cursor: crosshair; touch-action: pan-y;
    background: repeating-linear-gradient(90deg, transparent 0, transparent calc(12.5% - 1px), var(--grid-line) calc(12.5% - 1px), var(--grid-line) 12.5%), var(--bg);
    color: var(--track-color);
  }
  .track.selected .region {
    background: repeating-linear-gradient(90deg, transparent 0, transparent calc(12.5% - 1px), var(--grid-line) calc(12.5% - 1px), var(--grid-line) 12.5%), var(--surface);
  }
  .track.drop-target .region,
  .track.file-drop .region {
    outline: 2px dashed var(--yellow);
    outline-offset: -2px;
    background: color-mix(in srgb, var(--yellow) 10%, var(--surface));
  }
  .track.muted .region { opacity: .38; }
  .clip {
    position: absolute; top: 12px; bottom: 12px; padding: 0 .55rem; justify-content: flex-start; overflow: hidden;
    text-overflow: ellipsis; font-size: .62rem; border-radius: 4px; color: var(--text);
    background: color-mix(in srgb, var(--track-color) 22%, var(--surface)); border: 1px solid var(--track-color);
    touch-action: none; user-select: none;
  }
  .clip:hover:not(:disabled) { background: color-mix(in srgb, var(--track-color) 34%, var(--surface)); border-color: var(--track-color); }
  .clip.selected { color: #000; background: var(--yellow); border-color: var(--yellow); }
  .clip.selected:hover:not(:disabled) { background: var(--yellow-2); border-color: var(--yellow-2); }
  .draggable .clip { cursor: grab; }
  .draggable .clip:active { cursor: grabbing; }
  .clip::before, .clip::after {
    content: ''; position: absolute; top: 0; bottom: 0; width: 10px; cursor: col-resize;
    transition: background .1s ease;
  }
  .clip::before { left: 0; border-radius: 3px 0 0 3px; }
  .clip::after { right: 0; border-radius: 0 3px 3px 0; }
  .draggable .clip:hover::before { background: linear-gradient(90deg, rgba(255, 255, 255, .38) 0, rgba(255, 255, 255, .12) 4px, transparent 10px); }
  .draggable .clip:hover::after { background: linear-gradient(270deg, rgba(255, 255, 255, .38) 0, rgba(255, 255, 255, .12) 4px, transparent 10px); }
  .draggable .clip.selected:hover::before { background: linear-gradient(90deg, rgba(0, 0, 0, .35) 0, rgba(0, 0, 0, .12) 4px, transparent 10px); }
  .draggable .clip.selected:hover::after { background: linear-gradient(270deg, rgba(0, 0, 0, .35) 0, rgba(0, 0, 0, .12) 4px, transparent 10px); }

  .region svg { position: absolute; inset: 0; width: 100%; height: 100%; display: block; background: color-mix(in srgb, var(--track-color) 8%, transparent); }
  .region rect { fill: currentColor; stroke: currentColor; stroke-width: .5px; }

  .snap-guide {
    position: absolute; top: 0; bottom: 0; width: 1px; background: #22d3ee;
    box-shadow: 0 0 6px rgba(34, 211, 238, .8); z-index: 9; pointer-events: none;
  }
  .cursor { position: absolute; top: 0; bottom: 0; left: calc(var(--head-w) + var(--cursor-px)); width: 1px; background: var(--yellow); z-index: 8; pointer-events: none; }
  .none { padding: 1.5rem; font-size: .8rem; color: var(--muted); }

  .drag-hud {
    position: fixed; z-index: 60; pointer-events: none;
    display: inline-flex; align-items: center; gap: .3rem;
    padding: .22rem .5rem; border-radius: 4px;
    background: rgba(12, 12, 16, .92); border: 1px solid var(--yellow);
    color: var(--yellow); font-size: .68rem; font-variant-numeric: tabular-nums;
    box-shadow: 0 4px 14px rgba(0, 0, 0, .45);
  }
  .drag-hud em { font-style: normal; color: var(--muted); }

  .ctx-menu {
    position: fixed; z-index: 70; min-width: 168px; padding: .28rem;
    background: var(--raised); border: 1px solid var(--line-2); border-radius: 6px;
    box-shadow: 0 8px 24px rgba(0, 0, 0, .55);
    display: flex; flex-direction: column; gap: .12rem;
  }
  .ctx-menu button {
    width: 100%; text-align: left; justify-content: flex-start;
    padding: .34rem .55rem; font-size: .72rem; border: 0; border-radius: 4px; background: transparent;
    color: var(--text);
  }
  .ctx-menu button:hover:not(:disabled) { background: var(--surface); color: var(--yellow); }
  .ctx-menu button:disabled { opacity: .4; cursor: not-allowed; }
  .ctx-menu button.danger:hover:not(:disabled) { color: var(--red); }
  .ctx-menu hr { border: 0; border-top: 1px solid var(--line); margin: .18rem .2rem; }

  @media (max-width: 650px) {
    .lanes { --track-height: 96px; max-height: 52vh; }
  }
</style>
