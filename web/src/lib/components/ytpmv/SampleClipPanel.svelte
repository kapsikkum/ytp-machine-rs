<script lang="ts">
  import { onDestroy } from 'svelte';
  import { errorText } from '#lib/api.ts';
  import { fetchSampleVideo } from '#lib/ytpmv/extraApi.ts';
  import type { Part } from '#lib/ytpmv/model.ts';

  let {
    part,
    defaultVoice = '',
    open = false,
    ontakechange
  }: {
    part: Part;
    defaultVoice?: string;
    open?: boolean;
    ontakechange?: (part: Part) => void;
  } = $props();

  let videoUrl = $state<string | null>(null);
  let loading = $state(false);
  let videoError = $state('');
  let ctl: AbortController | null = null;
  let lastKey = '';

  function revoke() {
    if (videoUrl) {
      URL.revokeObjectURL(videoUrl);
      videoUrl = null;
    }
  }

  onDestroy(() => {
    ctl?.abort();
    revoke();
  });

  $effect(() => {
    if (!open) {
      ctl?.abort();
      ctl = null;
      return;
    }
    const text = part.text.trim();
    const corpus = part.corpus || defaultVoice || '';
    const hit = part.isDrums && part.hit ? part.role.split(':')[1] || 'perc' : null;
    const key = `${part.id}|${corpus}|${text}|${part.take}|${hit ?? ''}`;
    if (key === lastKey) return;
    lastKey = key;

    ctl?.abort();
    ctl = null;
    revoke();
    videoError = '';

    if (!text) return;
    const ac = new AbortController();
    ctl = ac;
    loading = true;
    fetchSampleVideo({ text, take: part.take, corpus: corpus || undefined, hit }, ac.signal)
      .then((url) => {
        if (ac.signal.aborted) {
          URL.revokeObjectURL(url);
          return;
        }
        revoke();
        videoUrl = url;
      })
      .catch((e) => {
        if (e instanceof DOMException && e.name === 'AbortError') return;
        videoError = errorText(e);
      })
      .finally(() => {
        if (ctl === ac) loading = false;
      });
  });

  function onTakeInput(raw: string) {
    if (!raw) return;
    const max = Math.max(1, part.takesCount);
    const num = Math.trunc(Number(raw));
    if (!Number.isFinite(num)) return;
    part.take = Math.max(0, Math.min(max - 1, num - 1));
    ontakechange?.(part);
  }
</script>

{#if open}
  <div class="sample-panel">
    {#if videoUrl}
      <video src={videoUrl} controls preload="metadata" aria-label="Source sample for {part.instrument}">
        <track kind="captions" />
      </video>
    {:else if loading}
      <p class="clip-status">Loading sample video…</p>
    {:else if videoError}
      <p class="clip-err">{videoError}</p>
    {:else if !part.text.trim()}
      <p class="clip-status">Type a word above to preview its clip.</p>
    {/if}
    <div class="take-row">
      <label>
        take
        <input
          type="number"
          min="1"
          max={Math.max(1, part.takesCount)}
          value={part.take + 1}
          aria-label="Take number for {part.instrument}"
          oninput={(e) => onTakeInput(e.currentTarget.value)}
        />
      </label>
      <span class="take-total">of {Math.max(1, part.takesCount)}</span>
    </div>
    <p class="source-desc">{part.sampleSource || (part.text.trim() ? 'Sample metadata loading…' : 'No sample chosen')}</p>
  </div>
{/if}

<style>
  .sample-panel { margin-top: .6rem; padding-top: .5rem; border-top: 1px solid var(--line); }
  video { width: 100%; max-height: 14rem; background: #000; border-radius: 6px; margin-bottom: .45rem; }
  .take-row { display: flex; align-items: center; gap: .5rem; flex-wrap: wrap; }
  .take-row label { display: inline-flex; align-items: center; gap: .4rem; font-size: .74rem; color: var(--muted); }
  .take-row input { width: 5rem; font-size: .74rem; min-height: 30px; }
  .take-total, .source-desc, .clip-status { color: var(--muted); font-size: .72rem; line-height: 1.5; overflow-wrap: anywhere; }
  .source-desc { margin-top: .35rem; }
  .clip-err { color: var(--red); font-size: .72rem; margin-bottom: .4rem; }
</style>
