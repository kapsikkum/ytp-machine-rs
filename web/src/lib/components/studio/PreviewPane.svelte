<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import { errorText } from '#lib/api.ts';
  import { clock } from '#lib/timeline.ts';

  // Plays a project by rendering it a window at a time on the server
  // (POST /api/preview): the window under the playhead is shown while the next
  // one is fetched into the hidden second <video>, and the two swap at the
  // seam. Scrubbing fetches the window the playhead lands in; windows are
  // aligned, so a replay (or the same spot after a scrub) is a cache hit
  // here and on the server.
  const WINDOW = 8;
  const MIN_PIP = 0.08;

  type Loader = (start: number, length: number, signal: AbortSignal) => Promise<Blob>;
  type Entry = { start: number; url?: string; err?: string; done: Promise<void>; abort: AbortController };
  type PipBox = { x: number; y: number; w: number; h: number };
  type PipMode = 'move' | 'nw' | 'ne' | 'sw' | 'se';

  let {
    playhead = $bindable(0),
    duration,
    playing = $bindable(false),
    load = null,
    version = '',
    note = '',
    width = 1280,
    height = 720,
    fps = 30,
    pipPlace = null,
    pipEditable = false,
    onpipchange
  }: {
    playhead?: number;
    duration: number;
    playing?: boolean;
    load?: Loader | null;
    version?: string;
    note?: string;
    width?: number;
    height?: number;
    fps?: number;
    pipPlace?: PipBox | null;
    pipEditable?: boolean;
    onpipchange?: (place: PipBox) => void;
  } = $props();

  const cache = new Map<number, Entry>();
  let screenEl = $state<HTMLDivElement>();
  let videos = $state<HTMLVideoElement[]>([]);
  let front = $state(0);
  let current = -1;
  let buffering = $state(false);
  let error = $state('');
  let reported = 0;
  let shows = 0;
  let timer: ReturnType<typeof setInterval> | undefined;
  let seen = '\u0000';
  let showTimer: ReturnType<typeof setTimeout> | undefined;
  let versionTimer: ReturnType<typeof setTimeout> | undefined;

  let loop = $state(false);
  let rate = $state(1);
  let volume = $state(100);
  let muted = $state(false);
  let fullscreen = $state(false);

  const count = $derived(Math.max(1, Math.ceil(duration / WINDOW)));
  const ready = $derived(!!load && duration > 0);
  const safeW = $derived(width > 0 ? width : 1280);
  const safeH = $derived(height > 0 ? height : 720);
  const frameStep = $derived(1 / (fps > 0 ? fps : 30));

  function applyMediaSettings() {
    for (const v of videos) {
      if (!v) continue;
      v.playbackRate = rate;
      v.muted = muted;
      v.volume = Math.min(1, Math.max(0, volume / 100));
    }
  }

  $effect(() => {
    rate;
    volume;
    muted;
    applyMediaSettings();
  });

  function ensure(idx: number): Entry | null {
    if (!load || idx < 0 || idx >= count) return null;
    const have = cache.get(idx);
    if (have) return have;
    const abort = new AbortController();
    const entry: Entry = { start: idx * WINDOW, abort, done: Promise.resolve() };
    entry.done = load(entry.start, WINDOW, abort.signal).then(
      (blob) => {
        entry.url = URL.createObjectURL(blob);
      },
      (e) => {
        if (abort.signal.aborted) return;
        entry.err = errorText(e);
        // never cache failures: scrubbing away and back must retry
        if (cache.get(idx) === entry) cache.delete(idx);
      }
    );
    cache.set(idx, entry);
    return entry;
  }

  function drop(idx: number, e: Entry) {
    e.abort.abort();
    if (e.url) URL.revokeObjectURL(e.url);
    cache.delete(idx);
  }

  /** Keep the windows near `idx`; free the rest. */
  function trim(idx: number) {
    for (const [i, e] of [...cache]) if (i < idx - 1 || i > idx + 2) drop(i, e);
  }

  function clear() {
    shows += 1;
    for (const [i, e] of [...cache]) drop(i, e);
    for (const v of videos) {
      v?.pause();
      v?.removeAttribute('src');
      v?.load();
    }
    current = -1;
  }

  function metadata(v: HTMLVideoElement): Promise<void> {
    if (v.readyState >= 1) return Promise.resolve();
    return new Promise((resolve, reject) => {
      const done = (fn: () => void) => {
        clearTimeout(t);
        v.removeEventListener('loadedmetadata', onOk);
        v.removeEventListener('error', onErr);
        fn();
      };
      const onOk = () => done(resolve);
      const onErr = () => done(() => reject(new Error('the preview video could not be read')));
      const t = setTimeout(() => done(() => reject(new Error('the preview video timed out'))), 10000);
      v.addEventListener('loadedmetadata', onOk);
      v.addEventListener('error', onErr);
    });
  }

  function cancelPending() {
    clearTimeout(showTimer);
    showTimer = undefined;
  }

  /** Scrub target: fetch at once while playing, debounced while paused. */
  function showSoon(idx: number, offset: number) {
    cancelPending();
    if (playing) {
      void show(idx, offset);
      return;
    }
    showTimer = setTimeout(() => {
      showTimer = undefined;
      void show(idx, offset);
    }, 120);
  }

  function retry() {
    const idx = Math.min(count - 1, Math.floor(Math.max(0, playhead) / WINDOW));
    void show(idx, Math.max(0, playhead - idx * WINDOW));
  }

  function preloadNext(idx: number) {
    if (!playing) return;
    const n = ensure(idx + 1);
    if (!n) return;
    void n.done.then(() => {
      const back = videos[1 - front];
      if (current === idx && n.url && back && back.src !== n.url) back.src = n.url;
    });
  }

  /** Put window `idx` on screen at `offset` seconds into it. */
  async function show(idx: number, offset: number) {
    cancelPending();
    const token = ++shows;
    // abort stale in-flight fetches (keep idx+1 only while playing)
    for (const [i, x] of [...cache]) {
      if (i === idx || (playing && i === idx + 1)) continue;
      if (!x.url && !x.err) drop(i, x);
    }
    const e = ensure(idx);
    if (!e) return;
    buffering = true;
    error = '';
    videos[front]?.pause();
    trim(idx);
    await e.done;
    if (token !== shows) return;
    buffering = false;
    if (!e.url) {
      error = e.err ?? 'the preview did not come';
      playing = false;
      return;
    }
    const v = videos[front];
    current = idx;
    if (v.src !== e.url) v.src = e.url;
    try {
      await metadata(v);
    } catch (err) {
      if (token !== shows) return;
      buffering = false;
      error = errorText(err);
      playing = false;
      return;
    }
    if (token !== shows) return;
    applyMediaSettings();
    v.currentTime = Math.min(offset, Math.max(0, (v.duration || offset) - 0.04));
    reported = idx * WINDOW + v.currentTime;
    if (playing) void v.play().catch(() => (playing = false));
    preloadNext(idx);
  }

  function seek(t: number) {
    const idx = Math.min(count - 1, Math.floor(Math.max(0, t) / WINDOW));
    const v = videos[front];
    reported = t;
    if (idx === current && v && v.readyState >= 1) {
      applyMediaSettings();
      v.currentTime = Math.max(0, t - idx * WINDOW);
      if (playing) void v.play().catch(() => (playing = false));
    } else {
      showSoon(idx, t - idx * WINDOW);
    }
  }

  function advance() {
    const next = current + 1;
    const front_ = videos[front];
    if (next >= count) {
      if (loop && duration > 0) {
        playhead = 0;
        seek(0);
        return;
      }
      front_.pause();
      playing = false;
      playhead = duration;
      return;
    }
    const e = cache.get(next);
    const back = videos[1 - front];
    if (e?.url && back.src === e.url && back.readyState >= 2) {
      front_.pause();
      front = 1 - front;
      current = next;
      applyMediaSettings();
      back.currentTime = 0;
      void back.play().catch(() => (playing = false));
      preloadNext(next);
      trim(next);
    } else {
      front_.pause();
      void show(next, 0);
    }
  }

  function tick() {
    const v = videos[front];
    if (!v || current < 0 || buffering) return;
    const t = current * WINDOW + v.currentTime;
    reported = t;
    playhead = Math.min(t, duration);
    if (!playing) return;
    if (v.ended || (Number.isFinite(v.duration) && v.currentTime >= v.duration - 0.05)) advance();
  }

  // Playing: follow the video with a timer (animation frames do not run in
  // every embedded browser).
  $effect(() => {
    if (!playing) {
      untrack(() => videos[front]?.pause());
      return;
    }
    untrack(() => {
      if (!ready) {
        playing = false;
        return;
      }
      if (playhead >= duration - 0.03 && duration > 0) playhead = 0;
      if (current < 0) seek(playhead);
      else if (!buffering) {
        applyMediaSettings();
        void videos[front].play().catch(() => (playing = false));
        preloadNext(current);
      }
    });
    timer = setInterval(tick, 60);
    return () => clearInterval(timer);
  });

  // A seek from outside (the timeline ruler).
  $effect(() => {
    const t = playhead;
    if (Math.abs(t - reported) < 0.03) return;
    untrack(() => {
      if (ready) seek(t);
      else reported = t;
    });
  });

  // A different project, or edits that change what the windows show.
  $effect(() => {
    const v = `${version}|${ready}`;
    if (v === seen) return;
    seen = v;
    clearTimeout(versionTimer);
    versionTimer = setTimeout(() => {
      versionTimer = undefined;
      untrack(() => {
        cancelPending();
        clear();
        error = '';
        if (ready) void show(Math.min(count - 1, Math.floor(playhead / WINDOW)), playhead % WINDOW);
      });
    }, 250);
  });

  onDestroy(() => {
    clearInterval(timer);
    clearTimeout(versionTimer);
    cancelPending();
    clear();
  });

  function stop() {
    playing = false;
    playhead = 0;
  }

  function stepFrame(dir: -1 | 1) {
    playing = false;
    const next = Math.min(duration, Math.max(0, playhead + dir * frameStep));
    playhead = Math.round(next * 10000) / 10000;
  }

  async function toggleFullscreen() {
    if (!screenEl) return;
    try {
      if (document.fullscreenElement === screenEl) {
        await document.exitFullscreen();
      } else {
        await screenEl.requestFullscreen();
      }
    } catch {
      // ignore fullscreen denial
    }
  }

  // Interactive PiP box drag / corner resize.
  let pipDraft = $state<PipBox | null>(null);
  let pipDrag: { mode: PipMode; startX: number; startY: number; orig: PipBox; rect: DOMRect } | null = null;

  const activePip = $derived(pipDraft ?? pipPlace);

  const clamp01 = (v: number) => Math.min(1, Math.max(0, v));
  const round4 = (v: number) => Math.round(v * 10000) / 10000;

  function beginPip(e: PointerEvent, mode: PipMode) {
    if (!pipEditable || !pipPlace || !screenEl || e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    const orig = { ...pipPlace };
    pipDrag = { mode, startX: e.clientX, startY: e.clientY, orig, rect: screenEl.getBoundingClientRect() };
    pipDraft = orig;
    (e.currentTarget as HTMLElement).setPointerCapture?.(e.pointerId);
  }

  function movePip(e: PointerEvent) {
    if (!pipDrag) return;
    const { mode, startX, startY, orig, rect } = pipDrag;
    const dx = rect.width > 0 ? (e.clientX - startX) / rect.width : 0;
    const dy = rect.height > 0 ? (e.clientY - startY) / rect.height : 0;

    let { x, y, w, h } = orig;
    const right = orig.x + orig.w;
    const bottom = orig.y + orig.h;

    if (mode === 'move') {
      x = Math.min(1 - w, Math.max(0, orig.x + dx));
      y = Math.min(1 - h, Math.max(0, orig.y + dy));
    } else {
      if (mode === 'nw' || mode === 'sw') {
        const nx = Math.min(right - MIN_PIP, Math.max(0, orig.x + dx));
        w = right - nx;
        x = nx;
      }
      if (mode === 'ne' || mode === 'se') {
        w = Math.min(1 - orig.x, Math.max(MIN_PIP, orig.w + dx));
      }
      if (mode === 'nw' || mode === 'ne') {
        const ny = Math.min(bottom - MIN_PIP, Math.max(0, orig.y + dy));
        h = bottom - ny;
        y = ny;
      }
      if (mode === 'sw' || mode === 'se') {
        h = Math.min(1 - orig.y, Math.max(MIN_PIP, orig.h + dy));
      }
    }

    pipDraft = {
      x: round4(clamp01(x)),
      y: round4(clamp01(y)),
      w: round4(Math.min(1 - clamp01(x), Math.max(MIN_PIP, w))),
      h: round4(Math.min(1 - clamp01(y), Math.max(MIN_PIP, h)))
    };
  }

  function endPip(e: PointerEvent) {
    if (!pipDrag) return;
    const el = e.currentTarget as HTMLElement;
    if (el.hasPointerCapture?.(e.pointerId)) el.releasePointerCapture(e.pointerId);
    const result = pipDraft;
    pipDrag = null;
    pipDraft = null;
    if (result) onpipchange?.(result);
  }
</script>

<svelte:document onfullscreenchange={() => (fullscreen = document.fullscreenElement === screenEl)} />

<section class="card preview">
  <div
    class="screen"
    bind:this={screenEl}
    style:aspect-ratio="{safeW} / {safeH}"
    style:width="min(100%, calc(44vh * {safeW} / {safeH}))"
  >
    {#each [0, 1] as i (i)}
      <!-- svelte-ignore a11y_media_has_caption -->
      <video bind:this={videos[i]} class:hidden={front !== i} playsinline></video>
    {/each}
    {#if pipEditable && activePip}
      <div
        class="pip-box"
        role="application"
        aria-label="Picture-in-picture placement"
        style:left="{activePip.x * 100}%"
        style:top="{activePip.y * 100}%"
        style:width="{activePip.w * 100}%"
        style:height="{activePip.h * 100}%"
        onpointerdown={(e) => beginPip(e, 'move')}
        onpointermove={movePip}
        onpointerup={endPip}
        onpointercancel={endPip}
      >
        <span class="pip-label">PiP {Math.round(activePip.w * 100)}×{Math.round(activePip.h * 100)}%</span>
        {#each (['nw', 'ne', 'sw', 'se'] as const) as corner (corner)}
          <span
            class="pip-handle {corner}"
            role="presentation"
            onpointerdown={(e) => beginPip(e, corner)}
            onpointermove={movePip}
            onpointerup={endPip}
            onpointercancel={endPip}
          ></span>
        {/each}
      </div>
    {/if}
    {#if !ready}
      <div class="empty">
        <b>no preview yet</b>
        <span>open a project from the Say or Song page, or add clips to the timeline</span>
      </div>
    {:else if error}
      <div class="over err">{error} <button type="button" class="retry" onclick={retry}>Retry</button></div>
    {:else if buffering}
      <div class="over">rendering preview…</div>
    {/if}
  </div>
  <div class="transport">
    <button type="button" aria-label="Return to start" title="Return to start" onclick={() => (playhead = 0)}>⏮</button>
    <button type="button" title="Step back 1 frame" aria-label="Step back 1 frame" onclick={() => stepFrame(-1)} disabled={!ready}>-1f</button>
    <button type="button" class="play" aria-pressed={playing} title="Play / pause" onclick={() => (playing = !playing)} disabled={!ready}>{playing ? '❚❚ Pause' : '▶ Play'}</button>
    <button type="button" title="Step forward 1 frame" aria-label="Step forward 1 frame" onclick={() => stepFrame(1)} disabled={!ready}>+1f</button>
    <button type="button" title="Stop" onclick={stop} disabled={!ready}>■ Stop</button>
    <button type="button" class:active={loop} aria-pressed={loop} title="Toggle loop playback" onclick={() => (loop = !loop)}>↻ Loop</button>
    <select class="rate" aria-label="Playback speed" title="Playback speed" bind:value={rate}>
      <option value={0.5}>0.5x</option>
      <option value={1}>1x</option>
      <option value={1.5}>1.5x</option>
      <option value={2}>2x</option>
    </select>
    <span class="vol-wrap">
      <button type="button" class:active={muted} aria-pressed={muted} title={muted ? 'Unmute preview' : 'Mute preview'} aria-label={muted ? 'Unmute preview' : 'Mute preview'} onclick={() => (muted = !muted)}>
        {muted || volume === 0 ? '🔇' : '🔊'}
      </button>
      <input
        type="range"
        min="0"
        max="100"
        step="1"
        bind:value={volume}
        aria-label="Preview volume"
        title="Volume: {volume}%"
        oninput={() => { if (muted && volume > 0) muted = false; }}
      />
    </span>
    <button type="button" title={fullscreen ? 'Exit fullscreen' : 'Fullscreen preview'} aria-label="Toggle fullscreen" onclick={toggleFullscreen}>⛶</button>
    <span class="clock">{clock(playhead)}</span>
    <span class="dur">/ {clock(duration)}</span>
    {#if note}<span class="note">{note}</span>{/if}
  </div>
</section>

<style>
  .preview { padding: .75rem; display: flex; flex-direction: column; gap: .6rem; min-width: 0; }
  .screen { position: relative; aspect-ratio: 16 / 9; width: min(100%, calc(44vh * 16 / 9)); margin: 0 auto; background: #000; border-radius: 8px; border: 1px solid var(--line-2); display: flex; align-items: center; justify-content: center; overflow: hidden; }
  video { position: absolute; inset: 0; width: 100%; height: 100%; object-fit: contain; }
  video.hidden { visibility: hidden; }
  .over { position: absolute; left: .6rem; bottom: .5rem; padding: .15rem .5rem; border-radius: 4px; background: rgba(0, 0, 0, .65); color: var(--dim); font-size: .7rem; pointer-events: none; }
  .over.err { color: var(--red); }
  .over.err .retry { pointer-events: auto; min-height: 0; margin-left: .3rem; padding: 0 .4rem; font-size: .68rem; border-radius: 3px; cursor: pointer; }
  .empty { display: flex; flex-direction: column; gap: .4rem; text-align: center; padding: 1rem; color: var(--dim); font-size: .75rem; }
  .empty b { font-family: Impact, 'Arial Black', sans-serif; font-weight: 400; letter-spacing: 1px; font-size: 1.3rem; color: var(--line-2); }

  .pip-box {
    position: absolute; z-index: 5; box-sizing: border-box;
    border: 2px dashed var(--yellow); background: rgba(255, 229, 0, .12);
    cursor: move; touch-action: none; user-select: none;
  }
  .pip-label {
    position: absolute; top: 3px; left: 4px; padding: .08rem .32rem; border-radius: 3px;
    background: rgba(0, 0, 0, .72); color: var(--yellow); font-size: .62rem; pointer-events: none;
    font-variant-numeric: tabular-nums;
  }
  .pip-handle {
    position: absolute; width: 12px; height: 12px; border-radius: 2px;
    background: var(--yellow); border: 1px solid #000; touch-action: none;
  }
  .pip-handle.nw { top: -6px; left: -6px; cursor: nwse-resize; }
  .pip-handle.ne { top: -6px; right: -6px; cursor: nesw-resize; }
  .pip-handle.sw { bottom: -6px; left: -6px; cursor: nesw-resize; }
  .pip-handle.se { bottom: -6px; right: -6px; cursor: nwse-resize; }

  .transport { display: flex; align-items: center; gap: .35rem; flex-wrap: wrap; }
  .transport button { min-height: 32px; border-radius: 4px; font-size: .74rem; padding: .2rem .5rem; }
  .transport button.active { color: var(--yellow); border-color: var(--yellow); }
  .play { min-width: 90px; color: #0b0b0c; background: var(--green); border-color: var(--green); font-weight: 700; }
  .play:hover:not(:disabled) { background: var(--green); border-color: var(--green); filter: brightness(1.1); }
  .play[aria-pressed='true'] { background: var(--yellow); border-color: var(--yellow); }
  .rate { min-height: 32px; font-size: .72rem; padding: .15rem .35rem; border-radius: 4px; }
  .vol-wrap { display: inline-flex; align-items: center; gap: .25rem; }
  .vol-wrap input { width: 68px; accent-color: var(--yellow); cursor: pointer; }
  .clock { font-size: 1.05rem; color: var(--yellow); min-width: 6rem; font-variant-numeric: tabular-nums; margin-left: .35rem; }
  .dur { color: var(--dim); font-size: .75rem; }
  .note { color: var(--dim); font-size: .68rem; margin-left: auto; }
</style>
