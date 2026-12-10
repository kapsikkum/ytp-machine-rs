<script lang="ts">
  import { onMount } from 'svelte';
  import { corpora, loadCorpora, selectedVoice, watchCorpora } from '#lib/voice.ts';

  // The header's "voice" picker, as on the existing pages: only shown when
  // there is a choice to make.
  let { label = 'voice', title = '' }: { label?: string; title?: string } = $props();

  onMount(() => {
    watchCorpora();
    void loadCorpora();
  });
</script>

{#if $corpora.length > 0}
  <label class="pill-select" {title}>{label}
    <select bind:value={$selectedVoice}>
      {#each $corpora as c (c.name)}<option value={c.name}>{c.name}</option>{/each}
    </select>
  </label>
{:else}
  <span class="meta"><a href="/editor" title="Open corpus editor">no corpus</a></span>
{/if}

<style>
  .meta { font-size: .72rem; color: var(--dim); white-space: nowrap; }
  .meta a { color: inherit; text-decoration: none; }
  .meta a:hover { color: var(--text); text-decoration: underline; }
</style>
