<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { api } from '#lib/api.ts';
  import { formatBytes } from '#lib/store.ts';
  import type { JobRecord, JobState, YtpmvReport } from '#lib/types.ts';

  export interface RenderQueueJob extends JobRecord {
    title?: string;
    summary?: string;
    midiId?: string;
    signature?: string;
    missing?: boolean;
  }

  type SortMode = 'active' | 'newest' | 'oldest' | 'title';
  type FilterMode = 'all' | 'active' | 'done' | 'failed';

  let {
    jobs,
    expandedJobId = $bindable<string | null>(null),
    highlightedJobId = null,
    currentMidiId = null,
    canRender = false,
    rendering = false,
    onrender,
    oncancel,
    onrefresh,
    ondelete,
    onexport,
    onstudio
  }: {
    jobs: RenderQueueJob[];
    expandedJobId?: string | null;
    highlightedJobId?: string | null;
    currentMidiId?: string | null;
    canRender?: boolean;
    rendering?: boolean;
    onrender?: () => void;
    oncancel?: (jobId: string) => void;
    onrefresh?: () => void;
    ondelete?: (jobId: string) => void;
    onexport?: (jobId: string) => void;
    onstudio?: (job: RenderQueueJob) => void;
  } = $props();

  let sortBy = $state<SortMode>('active');
  let filterBy = $state<FilterMode>('all');
  let collapsed = $state(false);
  let nowMs = $state(Date.now());
  let videoErrors = $state<Record<string, boolean>>({});
  const videoEls = new Map<string, HTMLVideoElement>();
  let clockTimer: ReturnType<typeof setInterval> | undefined;

  onMount(() => {
    clockTimer = setInterval(() => {
      nowMs = Date.now();
    }, 30_000);
  });

  onDestroy(() => {
    clearInterval(clockTimer);
    for (const el of videoEls.values()) el.pause();
    videoEls.clear();
  });

  const isActive = (s: JobState) => s === 'queued' || s === 'running';

  function displayTitle(j: RenderQueueJob): string {
    return (j.title || j.text || j.id).trim();
  }

  function timestampMs(iso: string | undefined): number {
    if (!iso) return 0;
    const t = Date.parse(iso);
    return Number.isFinite(t) ? t : 0;
  }

  function relativeTime(iso: string | undefined, refMs: number): string {
    const t = timestampMs(iso);
    if (!t) return '—';
    const diff = Math.max(0, Math.floor((refMs - t) / 1000));
    if (diff < 10) return 'just now';
    if (diff < 60) return `${diff}s ago`;
    const mins = Math.floor(diff / 60);
    if (mins < 60) return `${mins}m ago`;
    const hrs = Math.floor(mins / 60);
    if (hrs < 24) return `${hrs}h ago`;
    const days = Math.floor(hrs / 24);
    if (days < 7) return `${days}d ago`;
    return new Date(t).toLocaleDateString();
  }

  function ytpmvReport(j: RenderQueueJob): YtpmvReport | undefined {
    if (j.kind && j.kind !== 'ytpmv') return undefined;
    const r = j.report as unknown as YtpmvReport | undefined;
    if (r && typeof r.duration === 'number' && Array.isArray(r.size)) return r;
    return undefined;
  }

  function jobSummary(j: RenderQueueJob): string {
    if (j.summary) return j.summary;
    const parts: string[] = [];
    const rep = ytpmvReport(j);
    if (rep) parts.push(`${rep.duration.toFixed(1)}s`, `${rep.size[0]}×${rep.size[1]}`);
    else if (typeof j.duration === 'number') parts.push(`${j.duration.toFixed(1)}s`);
    if (typeof j.size_bytes === 'number' && j.size_bytes > 0) parts.push(formatBytes(j.size_bytes));
    return parts.join(' · ');
  }

  function resultSrc(j: RenderQueueJob): string {
    return j.result_url || api.jobs.resultUrl(j.id);
  }

  function downloadName(j: RenderQueueJob): string {
    const base = displayTitle(j).replace(/[^\w.\- ]+/g, '_').trim() || 'ytpmv';
    return `${base}.mp4`;
  }

  function stateLabel(j: RenderQueueJob): string {
    if (j.state === 'running') {
      return j.progress >= 0 && Number.isFinite(j.progress)
        ? `running ${Math.round(Math.max(0, Math.min(1, j.progress)) * 100)}%`
        : 'running';
    }
    return j.state;
  }

  function toggleExpand(id: string): void {
    if (expandedJobId === id) {
      videoEls.get(id)?.pause();
      expandedJobId = null;
    } else {
      if (expandedJobId) videoEls.get(expandedJobId)?.pause();
      expandedJobId = id;
    }
  }

  function bindVideo(node: HTMLVideoElement, id: string) {
    videoEls.set(id, node);
    return {
      destroy() {
        node.pause();
        if (videoEls.get(id) === node) videoEls.delete(id);
      }
    };
  }

  const runningCount = $derived(jobs.filter((j) => j.state === 'running').length);
  const queuedCount = $derived(jobs.filter((j) => j.state === 'queued').length);
  const pastCount = $derived(jobs.filter((j) => !isActive(j.state)).length);

  const countBadge = $derived.by(() => {
    if (jobs.length === 0) return 'empty';
    const bits: string[] = [];
    if (runningCount > 0) bits.push(`${runningCount} running`);
    if (queuedCount > 0) bits.push(`${queuedCount} queued`);
    if (pastCount > 0 || bits.length === 0) bits.push(`${pastCount} past`);
    return bits.join(' · ');
  });

  const visibleJobs = $derived.by(() => {
    const filtered = jobs.filter((j) => {
      if (filterBy === 'active') return isActive(j.state);
      if (filterBy === 'done') return j.state === 'done';
      if (filterBy === 'failed') return j.state === 'failed' || j.state === 'cancelled';
      return true;
    });

    const rank = (s: JobState) => (s === 'running' ? 0 : s === 'queued' ? 1 : 2);
    return [...filtered].sort((a, b) => {
      if (sortBy === 'active') {
        const ra = rank(a.state);
        const rb = rank(b.state);
        if (ra !== rb) return ra - rb;
        return timestampMs(b.created_at) - timestampMs(a.created_at);
      }
      if (sortBy === 'newest') {
        return timestampMs(b.created_at) - timestampMs(a.created_at);
      }
      if (sortBy === 'oldest') {
        return timestampMs(a.created_at) - timestampMs(b.created_at);
      }
      const ta = displayTitle(a);
      const tb = displayTitle(b);
      const cmp = ta.localeCompare(tb, undefined, { sensitivity: 'base' });
      return cmp !== 0 ? cmp : timestampMs(b.created_at) - timestampMs(a.created_at);
    });
  });

  const filterTabs: { id: FilterMode; label: string }[] = [
    { id: 'all', label: 'All' },
    { id: 'active', label: 'Active' },
    { id: 'done', label: 'Done' },
    { id: 'failed', label: 'Failed' }
  ];
</script>

<aside class="queue-panel" aria-label="Render Queue">
  <header class="q-header">
    <div class="q-title-row">
      <div class="q-title-group">
        <h2>Render Queue</h2>
        <span class="q-count" aria-live="polite">{countBadge}</span>
      </div>
      <div class="q-header-actions">
        {#if canRender && onrender}
          <button type="button" class="q-btn primary" disabled={rendering} onclick={onrender}>
            {rendering ? 'Queuing…' : '+ Render'}
          </button>
        {/if}
        {#if onrefresh}
          <button type="button" class="q-icon-btn" title="Refresh queue" aria-label="Refresh queue" onclick={onrefresh}>↻</button>
        {/if}
        <button
          type="button"
          class="q-icon-btn"
          title={collapsed ? 'Expand render queue' : 'Collapse render queue'}
          aria-expanded={!collapsed}
          onclick={() => (collapsed = !collapsed)}
        >{collapsed ? '▸' : '▾'}</button>
      </div>
    </div>

    {#if !collapsed}
      <div class="q-controls">
        <div class="q-filters" role="group" aria-label="Filter renders">
          {#each filterTabs as f (f.id)}
            <button
              type="button"
              class="q-pill"
              class:on={filterBy === f.id}
              aria-pressed={filterBy === f.id}
              onclick={() => (filterBy = f.id)}
            >{f.label}</button>
          {/each}
        </div>
        <select class="q-sort" bind:value={sortBy} aria-label="Sort renders">
          <option value="active">Active first</option>
          <option value="newest">Newest first</option>
          <option value="oldest">Oldest first</option>
          <option value="title">Title A–Z</option>
        </select>
      </div>
    {/if}
  </header>

  {#if !collapsed}
    <div class="queue-list">
      {#if visibleJobs.length === 0}
        <div class="q-empty">
          {#if jobs.length === 0}
            No renders yet. Click <b>render video</b> to queue your first YTPMV.
          {:else}
            No renders match this filter.
          {/if}
        </div>
      {:else}
        {#each visibleJobs as job (job.id)}
          {@const done = job.state === 'done'}
          {@const active = isActive(job.state)}
          {@const expanded = done && expandedJobId === job.id}
          {@const summary = jobSummary(job)}
          {@const rep = ytpmvReport(job)}
          {@const url = resultSrc(job)}
          {@const pct = job.progress >= 0 && Number.isFinite(job.progress) ? Math.round(Math.max(0, Math.min(1, job.progress)) * 100) : -1}

          <article
            class="q-card"
            class:active
            class:done
            class:expanded
            class:highlighted={highlightedJobId === job.id}
            class:current-song={Boolean(currentMidiId && job.midiId === currentMidiId)}
          >
            <div class="q-card-top">
              {#if done}
                <button
                  type="button"
                  class="q-card-toggle"
                  aria-expanded={expanded}
                  onclick={() => toggleExpand(job.id)}
                >
                  <span class="q-card-title" title={displayTitle(job)}>{displayTitle(job)}</span>
                  <span class="q-card-meta">
                    <span class="q-state state-{job.state}">{stateLabel(job)}</span>
                    <span class="q-time">{relativeTime(job.finished_at || job.created_at, nowMs)}</span>
                    {#if summary}<span class="q-summary">{summary}</span>{/if}
                  </span>
                </button>
                <div class="q-card-actions">
                  <button
                    type="button"
                    class="q-mini-btn preview-toggle"
                    class:on={expanded}
                    aria-expanded={expanded}
                    onclick={() => toggleExpand(job.id)}
                  >{expanded ? '▾ hide' : '▶ preview'}</button>
                </div>
              {:else}
                <div class="q-card-info">
                  <span class="q-card-title" title={displayTitle(job)}>{displayTitle(job)}</span>
                  <span class="q-card-meta">
                    <span class="q-state state-{job.state}">{stateLabel(job)}</span>
                    <span class="q-time">{relativeTime(job.created_at, nowMs)}</span>
                  </span>
                </div>
                <div class="q-card-actions">
                  {#if active && oncancel}
                    <button type="button" class="q-mini-btn danger" onclick={() => oncancel(job.id)}>Cancel</button>
                  {:else if !active && ondelete}
                    <button
                      type="button"
                      class="q-mini-btn"
                      title="Remove from queue"
                      aria-label="Remove from queue"
                      onclick={() => ondelete(job.id)}
                    >×</button>
                  {/if}
                </div>
              {/if}
            </div>

            {#if active}
              <div class="q-progress-wrap">
                {#if job.message}
                  <div class="q-stage" title={job.message}>{job.message}</div>
                {/if}
                <div class="q-bar-track">
                  <div
                    class="q-bar-fill"
                    class:indeterminate={pct < 0 || job.state === 'queued'}
                    style:width={pct >= 0 && job.state === 'running' ? `${pct}%` : undefined}
                  ></div>
                </div>
              </div>
            {:else if job.state === 'failed' || job.state === 'cancelled'}
              {#if job.error || job.message}
                <p class="q-err" title={job.error || job.message}>{job.error || job.message}</p>
              {/if}
            {/if}

            {#if expanded}
              <div class="q-player-drop">
                {#if job.missing || videoErrors[job.id]}
                  <p class="q-missing">Video file is no longer available on the server.</p>
                {:else}
                  <video
                    use:bindVideo={job.id}
                    class="q-video"
                    src={url}
                    controls
                    playsinline
                    preload="metadata"
                    onerror={() => {
                      videoErrors = { ...videoErrors, [job.id]: true };
                    }}
                  ><track kind="captions" /></video>
                {/if}

                <div class="q-links">
                  {#if !job.missing && !videoErrors[job.id]}
                    <a class="q-link" href={url} download={downloadName(job)}>Download</a>
                    <a class="q-link" href={url} target="_blank" rel="noopener noreferrer">Pop out</a>
                  {/if}
                  {#if onexport && !job.missing}
                    <button type="button" class="q-link" onclick={() => onexport(job.id)}>Export…</button>
                  {/if}
                  {#if onstudio}
                    <button type="button" class="q-link" onclick={() => onstudio(job)}>Studio</button>
                  {/if}
                  {#if ondelete}
                    <button type="button" class="q-link danger" onclick={() => ondelete(job.id)}>Delete</button>
                  {/if}
                </div>

                {#if rep?.problems?.length}
                  {#each rep.problems as p, i (i)}<p class="q-warn">{p}</p>{/each}
                {/if}
                {#if job.warnings?.length}
                  {#each job.warnings as w, i (i)}<p class="q-warn">{w}</p>{/each}
                {/if}
              </div>
            {/if}
          </article>
        {/each}
      {/if}
    </div>
  {/if}
</aside>

<style>
  .queue-panel {
    background: var(--panel, var(--surface));
    border: 1px solid var(--border, var(--line));
    border-radius: 6px;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .q-header {
    padding: .7rem .8rem;
    border-bottom: 1px solid var(--border, var(--line));
    background: rgba(255, 255, 255, .02);
    display: flex;
    flex-direction: column;
    gap: .55rem;
  }

  .q-title-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: .5rem;
  }

  .q-title-group {
    display: flex;
    align-items: center;
    gap: .5rem;
    min-width: 0;
    flex-wrap: wrap;
  }

  h2 {
    font-size: .78rem;
    font-weight: 600;
    letter-spacing: .8px;
    text-transform: uppercase;
    color: var(--text);
    margin: 0;
  }

  .q-count {
    font-size: .66rem;
    padding: .12rem .45rem;
    border-radius: 999px;
    background: var(--raised);
    border: 1px solid var(--line-2);
    color: var(--muted);
    white-space: nowrap;
  }

  .q-header-actions {
    display: flex;
    align-items: center;
    gap: .35rem;
    flex: none;
  }

  .q-btn {
    min-height: 26px;
    padding: .2rem .55rem;
    font-size: .7rem;
    border-radius: 4px;
  }

  .q-btn.primary {
    background: var(--accent, var(--yellow));
    border-color: var(--accent, var(--yellow));
    color: #000;
  }

  .q-icon-btn {
    min-height: 26px;
    min-width: 26px;
    padding: .15rem .35rem;
    font-size: .74rem;
    border-radius: 4px;
    color: var(--muted);
  }

  .q-controls {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: .45rem;
    flex-wrap: wrap;
  }

  .q-filters {
    display: flex;
    gap: .25rem;
    flex-wrap: wrap;
  }

  .q-pill {
    min-height: 24px;
    padding: .12rem .48rem;
    font-size: .67rem;
    border-radius: 999px;
    background: transparent;
    border: 1px solid var(--border, var(--line));
    color: var(--muted);
  }

  .q-pill:hover {
    color: var(--text);
    border-color: var(--line-2);
  }

  .q-pill.on {
    background: var(--accent, var(--yellow));
    border-color: var(--accent, var(--yellow));
    color: #000;
    font-weight: 500;
  }

  .q-sort {
    font-size: .68rem;
    min-height: 24px;
    padding: .15rem 1.45rem .15rem .45rem;
    border-radius: 4px;
    background-position: calc(100% - 10px) 52%, calc(100% - 6px) 52%;
  }

  .queue-list {
    max-height: calc(100vh - 150px);
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: .45rem;
    padding: .55rem;
  }

  .q-empty {
    padding: 1.4rem .75rem;
    text-align: center;
    font-size: .72rem;
    line-height: 1.5;
    color: var(--muted);
  }

  .q-card {
    background: var(--raised);
    border: 1px solid var(--border, var(--line));
    border-radius: 5px;
    padding: .55rem .6rem;
    display: flex;
    flex-direction: column;
    gap: .4rem;
    transition: border-color .15s var(--ease), background .15s var(--ease);
  }

  .q-card:hover {
    border-color: var(--line-2);
  }

  .q-card.active {
    border-color: rgba(255, 229, 0, .45);
  }

  .q-card.highlighted {
    border-color: var(--accent, var(--yellow));
    box-shadow: 0 0 0 1px rgba(255, 229, 0, .2);
  }

  .q-card.expanded {
    border-color: var(--accent, var(--yellow));
    background: #1d1d21;
  }

  .q-card-top {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: .45rem;
  }

  .q-card-toggle {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: .25rem;
    background: transparent;
    border: 0;
    padding: 0;
    text-align: left;
    border-radius: 2px;
    white-space: normal;
    justify-content: flex-start;
  }

  .q-card-toggle:hover {
    background: transparent;
  }

  .q-card-info {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: .25rem;
  }

  .q-card-title {
    font-size: .76rem;
    font-weight: 500;
    color: var(--text);
    line-height: 1.25;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 100%;
  }

  .q-card-meta {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: .3rem .45rem;
    font-size: .64rem;
    color: var(--muted);
  }

  .q-state {
    display: inline-flex;
    align-items: center;
    padding: .05rem .38rem;
    border-radius: 999px;
    font-size: .62rem;
    border: 1px solid var(--line-2);
    background: var(--surface);
    color: var(--muted);
    text-transform: lowercase;
  }

  .q-state.state-running {
    color: var(--accent, var(--yellow));
    border-color: rgba(255, 229, 0, .45);
  }

  .q-state.state-queued {
    color: var(--blue);
    border-color: rgba(125, 211, 252, .35);
  }

  .q-state.state-done {
    color: var(--green);
    border-color: rgba(61, 220, 151, .35);
  }

  .q-state.state-failed {
    color: var(--red);
    border-color: rgba(255, 90, 90, .4);
  }

  .q-state.state-cancelled {
    color: var(--amber);
    border-color: rgba(255, 176, 32, .35);
  }

  .q-card-actions {
    display: flex;
    align-items: center;
    gap: .25rem;
    flex: none;
  }

  .q-mini-btn {
    min-height: 22px;
    padding: .1rem .42rem;
    font-size: .65rem;
    border-radius: 4px;
    color: var(--muted);
  }

  .q-mini-btn.preview-toggle.on {
    border-color: var(--accent, var(--yellow));
    color: var(--accent, var(--yellow));
  }

  .q-progress-wrap {
    display: flex;
    flex-direction: column;
    gap: .28rem;
  }

  .q-stage {
    font-size: .66rem;
    color: var(--muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .q-bar-track {
    height: 3px;
    background: var(--line);
    border-radius: 999px;
    overflow: hidden;
  }

  .q-bar-fill {
    height: 100%;
    width: 0;
    background: var(--accent, var(--yellow));
    transition: width .35s var(--ease);
  }

  .q-bar-fill.indeterminate {
    width: 35%;
    animation: q-indet 1.2s ease-in-out infinite alternate;
  }

  @keyframes q-indet {
    from { transform: translateX(0); }
    to { transform: translateX(185%); }
  }

  .q-err {
    font-size: .66rem;
    color: var(--red);
    line-height: 1.35;
    display: -webkit-box;
    line-clamp: 2;
    -webkit-line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }

  .q-player-drop {
    display: flex;
    flex-direction: column;
    gap: .45rem;
    padding-top: .35rem;
    border-top: 1px solid var(--border, var(--line));
  }

  .q-video {
    width: 100%;
    aspect-ratio: 16 / 9;
    background: #000;
    border-radius: 4px;
    object-fit: contain;
    display: block;
  }

  .q-missing {
    font-size: .68rem;
    color: var(--amber);
    padding: .35rem .45rem;
    background: rgba(255, 176, 32, .08);
    border-radius: 4px;
  }

  .q-links {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: .3rem;
  }

  .q-link {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    text-decoration: none;
    background: var(--surface);
    border: 1px solid var(--line-2);
    border-radius: 4px;
    padding: .18rem .48rem;
    font-size: .66rem;
    color: var(--text);
    cursor: pointer;
    min-height: 24px;
  }

  .q-link:hover {
    border-color: #4a4a52;
    background: #222226;
  }

  .q-link.danger {
    color: var(--red);
    border-color: #5a1f1f;
  }

  .q-warn {
    font-size: .64rem;
    color: var(--amber);
    line-height: 1.35;
  }

  @media (max-width: 1160px) {
    .queue-list {
      max-height: 460px;
    }
  }
</style>
