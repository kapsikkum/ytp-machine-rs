<script lang="ts">
  import { clock } from '#lib/timeline.ts';

  let {
    playhead = $bindable(0),
    duration,
    playing = false,
    paused = false,
    loading = false,
    buffering = false,
    loop = false,
    volume = 0.9,
    muted = false,
    soloCount = 0,
    useRange = $bindable(false),
    rangeStart = $bindable(0),
    rangeLength = $bindable(10),
    canUndo = false,
    canRedo = false,
    active = true,
    status = '',
    statusError = false,
    onTogglePlay,
    onStop,
    onScrub,
    onSkip,
    onRestart,
    onToggleLoop,
    onVolumeChange,
    onToggleMute,
    onundo,
    onredo,
    onrangechange
  }: {
    playhead?: number;
    duration: number;
    playing?: boolean;
    paused?: boolean;
    loading?: boolean;
    buffering?: boolean;
    loop?: boolean;
    volume?: number;
    muted?: boolean;
    soloCount?: number;
    useRange?: boolean;
    rangeStart?: number;
    rangeLength?: number;
    canUndo?: boolean;
    canRedo?: boolean;
    active?: boolean;
    status?: string;
    statusError?: boolean;
    onTogglePlay?: () => void;
    onStop?: () => void;
    onScrub?: (time: number) => void;
    onSkip?: (delta: number) => void;
    onRestart?: () => void;
    onToggleLoop?: () => void;
    onVolumeChange?: (volume: number) => void;
    onToggleMute?: () => void;
    onundo?: () => void;
    onredo?: () => void;
    onrangechange?: () => void;
  } = $props();

  const PRESET_LENGTHS = [6, 10, 15, 30];
  const lengthOptions = $derived(
    PRESET_LENGTHS.includes(rangeLength)
      ? PRESET_LENGTHS
      : [...PRESET_LENGTHS, rangeLength].toSorted((a, b) => a - b)
  );

  let scrubbing = $state(false);
  let scrubPreview = $state(0);

  const scrubMax = $derived(duration > 0 ? duration : 0.1);
  const shownTime = $derived(scrubbing ? scrubPreview : playhead);
  const clampedTime = $derived(Math.min(scrubMax, Math.max(0, Number.isFinite(shownTime) ? shownTime : 0)));
  const scrubPct = $derived(scrubMax > 0 ? (clampedTime / scrubMax) * 100 : 0);
  const clampedVol = $derived(Math.min(1.5, Math.max(0, Number.isFinite(volume) ? volume : 0.9)));
  const volPct = $derived(Math.round(clampedVol * 100));

  function fmtMmSs(sec: number): string {
    const s = Math.max(0, Math.floor(Number.isFinite(sec) ? sec : 0));
    const m = Math.floor(s / 60);
    const rem = s % 60;
    return `${String(m).padStart(2, '0')}:${String(rem).padStart(2, '0')}`;
  }

  function handleWindowKeyDown(e: KeyboardEvent) {
    if (!active || e.defaultPrevented || e.ctrlKey || e.altKey || e.metaKey) return;
    if (e.code !== 'Space') return;
    const target = e.target as HTMLElement | null;
    if (target?.closest('input, textarea, select, [contenteditable="true"], audio, video')) return;
    e.preventDefault();
    if (!e.repeat) onTogglePlay?.();
  }
</script>

<svelte:window onkeydown={handleWindowKeyDown} onpointerup={() => (scrubbing = false)} />

<div class="card wbcard">
  <div class="tools">
    <div class="transport-btns">
      <button
        type="button"
        class="icon-btn"
        title={useRange ? 'Jump to range start' : 'Jump to start'}
        aria-label={useRange ? 'Jump to range start' : 'Jump to start'}
        onclick={() => onRestart?.()}
      >⏮</button>
      <button
        type="button"
        class="skip-btn"
        title="Back 5 seconds"
        aria-label="Skip back 5 seconds"
        onclick={() => onSkip?.(-5)}
      >-5s</button>
      <button
        type="button"
        class="play"
        aria-pressed={playing || loading}
        aria-busy={loading}
        title={loading ? 'Cancel preparing stream' : playing ? 'Pause (Space)' : paused ? 'Resume (Space)' : 'Play (Space)'}
        onclick={() => onTogglePlay?.()}
      >
        {loading
          ? 'Preparing…'
          : playing
            ? '❚❚ Pause'
            : paused
              ? '▶ Play'
              : soloCount > 0
                ? `▶ Play solo (${soloCount})`
                : '▶ Play'}
      </button>
      <button
        type="button"
        class="stop-btn"
        title="Stop audio and cancel queued work"
        aria-label="Stop playback"
        onclick={() => onStop?.()}
      >■ Stop</button>
      <button
        type="button"
        class="skip-btn"
        title="Forward 5 seconds"
        aria-label="Skip forward 5 seconds"
        onclick={() => onSkip?.(5)}
      >+5s</button>
      <button
        type="button"
        class="loop-btn"
        class:on={loop}
        aria-pressed={loop}
        title={useRange ? 'Loop selected range' : 'Loop playback'}
        onclick={() => onToggleLoop?.()}
      >loop</button>
    </div>

    <div class="scrub-group">
      <input
        type="range"
        class="scrub"
        min="0"
        max={scrubMax}
        step="0.1"
        value={clampedTime}
        disabled={duration <= 0}
        aria-label="Playback position"
        style:--p="{scrubPct}%"
        onpointerdown={() => {
          scrubbing = true;
          scrubPreview = clampedTime;
        }}
        onpointercancel={() => (scrubbing = false)}
        oninput={(e) => {
          const v = Number(e.currentTarget.value);
          if (scrubbing) scrubPreview = v;
          else playhead = v;
        }}
        onchange={(e) => {
          const v = Number(e.currentTarget.value);
          scrubbing = false;
          playhead = v;
          onScrub?.(v);
        }}
      />
      <span class="clock" aria-live="off">{fmtMmSs(shownTime)} / {fmtMmSs(duration)}</span>
      {#if buffering}
        <span class="buffering-pill" role="status">buffering…</span>
      {/if}
    </div>

    <div class="vol-group">
      <button
        type="button"
        class="mute-btn"
        class:on={muted}
        aria-pressed={muted}
        title={muted ? 'Unmute audio' : 'Mute audio'}
        aria-label={muted ? 'Unmute audio' : 'Mute audio'}
        onclick={() => onToggleMute?.()}
      >
        {#if muted || clampedVol === 0}
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M11 5L6 9H2v6h4l5 4V5z" fill="currentColor" stroke="none" />
            <line x1="22" y1="9" x2="16" y2="15" />
            <line x1="16" y1="9" x2="22" y2="15" />
          </svg>
        {:else}
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M11 5L6 9H2v6h4l5 4V5z" fill="currentColor" stroke="none" />
            <path d="M15.54 8.46a5 5 0 0 1 0 7.07" />
            {#if clampedVol > 0.6}
              <path d="M19.07 4.93a10 10 0 0 1 0 14.14" />
            {/if}
          </svg>
        {/if}
      </button>
      <input
        type="range"
        class="vol-slider"
        min="0"
        max="1.5"
        step="0.01"
        value={clampedVol}
        title="{volPct}%"
        aria-label="Master volume ({volPct}%)"
        style:--p="{(clampedVol / 1.5) * 100}%"
        oninput={(e) => onVolumeChange?.(Number(e.currentTarget.value))}
      />
    </div>

    {#if onundo || onredo}
      <div class="history-btns">
        {#if onundo}
          <button type="button" disabled={!canUndo} title="Undo (Ctrl+Z)" onclick={onundo}>undo</button>
        {/if}
        {#if onredo}
          <button type="button" disabled={!canRedo} title="Redo (Ctrl+Shift+Z)" onclick={onredo}>redo</button>
        {/if}
      </div>
    {/if}
  </div>

  <details class="range">
    <summary class="hint">
      <span>
        {useRange
          ? `Selection · ${clock(rangeStart)}–${clock(Math.min(duration, rangeStart + rangeLength))}`
          : 'Whole song'}
      </span>
      · playback range
    </summary>
    <div class="preview-range">
      <label>
        <input
          type="checkbox"
          bind:checked={useRange}
          onchange={() => onrangechange?.()}
        /> Use range
      </label>
      <label>
        from
        <input
          type="number"
          bind:value={rangeStart}
          min="0"
          step="1"
          oninput={() => {
            useRange = true;
            playhead = Math.max(0, rangeStart);
            onrangechange?.();
          }}
        /> seconds
      </label>
      <label>
        length
        <select
          value={String(rangeLength)}
          onchange={(e) => {
            rangeLength = Number(e.currentTarget.value);
            useRange = true;
            onrangechange?.();
          }}
        >
          {#each lengthOptions as len (len)}
            <option value={String(len)}>{len} seconds{PRESET_LENGTHS.includes(len) ? '' : ' (selection)'}</option>
          {/each}
        </select>
      </label>
      <span>Without a range, Play continues from the playhead to the end. Shift + drag on the timeline selects a range. Solo affects playback only.</span>
    </div>
  </details>

  {#if status}<div class="hint msg" class:err={statusError} role="status">{status}</div>{/if}
</div>

<style>
  .wbcard {
    position: sticky;
    top: 0;
    z-index: 25;
    width: 100%;
    margin: 0;
    border-radius: 0;
    padding: .5rem 1rem;
    border-color: var(--border, var(--line));
    background: var(--panel, var(--surface));
  }
  .tools {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: .45rem .6rem;
  }
  .transport-btns {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: .3rem;
  }
  .tools button {
    min-height: 34px;
    min-width: 34px;
    padding: .3rem .55rem;
    font-size: .74rem;
    border-radius: 6px;
    border-color: var(--border, var(--line-2));
  }
  .icon-btn {
    padding: .3rem .5rem;
    color: var(--muted);
  }
  .icon-btn:hover:not(:disabled) {
    color: var(--text);
  }
  .skip-btn {
    color: var(--muted);
    font-variant-numeric: tabular-nums;
  }
  .skip-btn:hover:not(:disabled) {
    color: var(--text);
  }
  .play {
    min-width: 112px;
    min-height: 36px;
    padding: .4rem .85rem;
    color: #0b0b0c;
    background: var(--green);
    border-color: var(--green);
    font-size: .8rem;
    font-weight: 700;
  }
  .play:hover:not(:disabled) {
    background: var(--green);
    border-color: var(--green);
    filter: brightness(1.1);
  }
  .play[aria-pressed='true'] {
    background: var(--yellow);
    border-color: var(--yellow);
  }
  .stop-btn {
    padding: .3rem .65rem;
  }
  .loop-btn {
    color: var(--muted);
    padding: .3rem .6rem;
  }
  .loop-btn.on {
    border-color: var(--yellow);
    color: var(--yellow);
    background: rgba(255, 229, 0, .12);
  }
  .scrub-group {
    flex: 1 1 190px;
    display: flex;
    align-items: center;
    gap: .55rem;
    min-width: 160px;
  }
  .scrub {
    flex: 1;
    min-width: 80px;
  }
  .clock {
    font-size: .78rem;
    color: var(--yellow);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .buffering-pill {
    font-size: .68rem;
    line-height: 1;
    padding: .2rem .45rem;
    border-radius: 999px;
    border: 1px solid var(--amber, var(--yellow));
    color: var(--amber, var(--yellow));
    background: rgba(255, 176, 32, .12);
    white-space: nowrap;
  }
  .vol-group {
    display: flex;
    align-items: center;
    gap: .35rem;
    padding-left: .25rem;
    border-left: 1px solid var(--border, var(--line));
  }
  .mute-btn {
    min-width: 34px;
    padding: .3rem .45rem;
    color: var(--muted);
  }
  .mute-btn.on {
    border-color: var(--yellow);
    color: var(--yellow);
    background: rgba(255, 229, 0, .12);
  }
  .vol-slider {
    width: 82px;
  }
  .history-btns {
    display: flex;
    gap: .3rem;
  }
  .history-btns button {
    min-height: 32px;
    min-width: 0;
    padding: .25rem .55rem;
    color: var(--dim);
  }
  .history-btns button:not(:disabled) {
    color: var(--muted);
  }
  .range { margin-top: .2rem; }
  .range summary { font-size: .68rem; margin-top: .2rem; cursor: pointer; color: var(--muted); }
  .preview-range { display: flex; align-items: center; flex-wrap: wrap; gap: .6rem; margin-top: .5rem; font-size: .76rem; color: var(--muted); }
  .preview-range input[type='number'] { width: 5rem; }
  .msg { margin-top: .3rem; font-size: .7rem; }

  @media (max-width: 720px) {
    .vol-group {
      border-left: 0;
      padding-left: 0;
    }
  }
</style>
