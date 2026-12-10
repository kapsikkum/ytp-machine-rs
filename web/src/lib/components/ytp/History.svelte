<script lang="ts" module>
  import type { JobToken } from '#lib/types.ts';

  export interface PastEntry {
    jobId?: string;
    text: string;
    url?: string;
    tokens?: JobToken[];
    timeline?: { i: number; start: number; end: number }[];
    corpus?: string;
    seed?: string;
    warnings?: string[];
    duration?: number;
    size_bytes?: number;
    at: number;
  }
</script>

<script lang="ts">
  let {
    items,
    currentUrl = '',
    onplay,
    onuse,
    onclear
  }: {
    items: PastEntry[];
    currentUrl?: string;
    onplay?: (entry: PastEntry) => void;
    onuse: (text: string) => void;
    onclear: () => void;
  } = $props();

  let find = $state('');
  let showAll = $state(false);
  const HISTORY_SHOWN = 8;

  const matching = $derived(
    find.trim() ? items.filter((i) => i.text.toLowerCase().includes(find.trim().toLowerCase())) : items
  );
  const shown = $derived(showAll || find.trim() ? matching : matching.slice(0, HISTORY_SHOWN));

  function when(at: number): string {
    const s = Math.round((Date.now() - at) / 1000);
    if (s < 60) return 'just now';
    if (s < 3600) return `${Math.floor(s / 60)} min ago`;
    if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
    return `${Math.floor(s / 86400)} d ago`;
  }
</script>

{#if items.length}
  <section class="history">
    <div class="history-head">
      <h3>recent</h3>
      {#if items.length > HISTORY_SHOWN}
        <input type="search" bind:value={find} placeholder="find a past video…" aria-label="Find in history" />
      {/if}
      <button type="button" class="linkish" onclick={onclear}>clear</button>
    </div>
    <div class="list">
      {#each shown as p (`${p.jobId ?? ''}:${p.url ?? ''}:${p.at}`)}
        <div class="past" class:current={Boolean(currentUrl && p.url && currentUrl === p.url)}>
          <button
            type="button"
            class="replay"
            onclick={() => (p.url && onplay ? onplay(p) : onuse(p.text))}
            title={p.url ? 'play it' : 'put this back in the box'}
          >
            {#if p.url}<span class="play">▶</span>{/if}
            <span class="said">{p.text}</span>
            <span class="when">{when(p.at)}</span>
          </button>
          <button
            type="button"
            class="use"
            onclick={() => onuse(p.text)}
            title="put this text, effects and all, back in the box"
          >
            use this text
          </button>
        </div>
      {:else}
        <div class="hint">nothing matches</div>
      {/each}
    </div>
    {#if !find.trim() && items.length > HISTORY_SHOWN}
      <button type="button" class="linkish more" onclick={() => (showAll = !showAll)}>
        {showAll ? 'show fewer' : `show all ${items.length}`}
      </button>
    {/if}
  </section>
{/if}

<style>
  h3 { font-size: .7rem; letter-spacing: 1.5px; text-transform: uppercase; color: var(--dim); font-weight: 500; margin: .5rem .25rem .5rem; }
  .history-head { display: flex; align-items: center; gap: .75rem; }
  .history-head h3 { flex: 1; }
  input { max-width: 16rem; font-size: .78rem; padding: .3rem .6rem; }
  .list { display: flex; flex-direction: column; gap: .3rem; }
  .past {
    display: flex; align-items: center; gap: .75rem; width: 100%;
    border: 1px solid transparent; border-radius: 10px; padding: .55rem .7rem;
    color: var(--muted); transition: background .15s, border-color .15s, color .15s;
  }
  .past:hover { background: var(--surface); border-color: var(--line); color: var(--text); }
  .past.current { border-color: var(--line-2); color: var(--text); }
  .replay {
    display: flex; align-items: center; gap: .75rem; flex: 1; min-width: 0; text-align: left;
    background: none; border: none; padding: 0; color: inherit; cursor: pointer;
  }
  .replay:hover:not(:disabled) { background: none; }
  .play { color: var(--yellow); font-size: .8rem; }
  .said { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: .82rem; }
  .when { color: var(--dim); font-size: .7rem; white-space: nowrap; }
  .use { padding: .15rem .5rem; font-size: .7rem; border-radius: 999px; white-space: nowrap; opacity: .75; }
  .past:hover .use, .use:focus-visible { opacity: 1; }
  .more { margin: .4rem .7rem; }
</style>
