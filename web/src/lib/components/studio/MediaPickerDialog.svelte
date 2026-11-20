<script lang="ts">
  import { onMount } from 'svelte';
  import { api, errorText } from '#lib/api.ts';
  import { formatBytes } from '#lib/store.ts';
  import { mediaCompatibility } from '#lib/studio.ts';
  import { clock } from '#lib/timeline.ts';
  import type { MediaAsset } from '#lib/types.ts';

  const ACCEPT = '.mp4,.mov,.webm,.mkv,.wav,.mp3,.m4a,.aac,.flac,.ogg,.png,.jpg,.jpeg,.gif,.webp';

  let {
    trackKind,
    trackName,
    hasRoomAtPlayhead,
    playhead,
    onpick,
    onloaded,
    onclose
  }: {
    trackKind: 'video' | 'audio';
    trackName: string;
    hasRoomAtPlayhead: boolean;
    playhead: number;
    onpick: (asset: MediaAsset, placement: 'playhead' | 'end') => void;
    onloaded?: (assets: MediaAsset[]) => void;
    onclose: () => void;
  } = $props();

  let assets = $state<MediaAsset[]>([]);
  let usedBytes = $state<number | null>(null);
  let quotaBytes = $state<number | null>(null);
  let failedThumbs = $state<Record<string, boolean>>({});
  let loading = $state(true);
  let busy = $state(false);
  let error = $state('');
  let file = $state<File | null>(null);
  let input = $state<HTMLInputElement>();

  async function load() {
    loading = true;
    error = '';
    try {
      const res = await api.media.listWithUsage();
      assets = res.assets;
      usedBytes = res.used_bytes;
      quotaBytes = res.quota_bytes;
      failedThumbs = {};
      onloaded?.(res.assets);
    } catch (e) {
      error = errorText(e);
    } finally {
      loading = false;
    }
  }

  async function upload(e: SubmitEvent) {
    e.preventDefault();
    if (!file || busy) return;
    busy = true;
    error = '';
    try {
      await api.media.upload(file);
      file = null;
      if (input) input.value = '';
      await load();
    } catch (err) {
      error = errorText(err);
    } finally {
      busy = false;
    }
  }

  function details(a: MediaAsset): string {
    const bits: string[] = [];
    if (a.duration !== undefined) bits.push(`${a.duration.toFixed(1)} s`);
    if (a.width && a.height) bits.push(`${a.width} × ${a.height}`);
    const codecs = [a.video_codec, a.audio_codec].filter(Boolean).join(' / ');
    if (codecs) bits.push(codecs);
    bits.push(formatBytes(a.bytes));
    return bits.join(' · ');
  }

  onMount(() => {
    void load();
  });
</script>

<svelte:window onkeydown={(e) => { if (e.key === 'Escape' && !busy) onclose(); }} />

<div class="scrim" role="presentation">
  <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="media-picker-title">
    <div class="head">
      <h3 id="media-picker-title">add media to {trackName}</h3>
      <div class="head-right">
        {#if quotaBytes !== null}
          <span class="quota-readout" class:warn={quotaBytes === 0 || (usedBytes ?? 0) >= quotaBytes * 0.9}>
            {formatBytes(usedBytes ?? 0)} / {quotaBytes === 0 ? '0 MB' : formatBytes(quotaBytes)}
          </span>
        {/if}
        <a class="manage" href="/media">manage library</a>
      </div>
    </div>

    <p class="hint">
      {#if hasRoomAtPlayhead}
        Adds at {clock(playhead)} (clamped to the gap before the next clip) or at the end of the track.
      {:else}
        No room at {clock(playhead)} — compatible assets can still be added at the end of the track.
      {/if}
    </p>

    <form class="upload" onsubmit={upload}>
      <input type="file" accept={ACCEPT} bind:this={input} disabled={busy}
             onchange={(e) => (file = e.currentTarget.files?.[0] ?? null)}
             aria-label="Upload media file" />
      <button type="submit" disabled={busy || !file}>{busy ? 'uploading…' : 'upload'}</button>
    </form>

    {#if error}<p class="err" role="alert">{error}</p>{/if}

    {#if loading}
      <p class="hint">loading your media…</p>
    {:else}
      <ul class="assets">
        {#each assets as a (a.id)}
          {@const reason = mediaCompatibility(a, trackKind)}
          <li>
            <div class="lead">
              {#if (a.kind === 'video' || a.kind === 'image') && !failedThumbs[a.id]}
                <img class="thumb" src={api.media.thumbUrl(a.id)} alt="" loading="lazy"
                     onerror={() => (failedThumbs[a.id] = true)} />
              {:else}
                <span class="thumb thumb-placeholder" aria-hidden="true">{a.kind === 'audio' ? '♪' : a.kind}</span>
              {/if}
              <div class="info">
                <div class="top">
                  <span class="name">{a.name}</span>
                  <span class="tag">{a.kind}</span>
                </div>
                <span class="meta">{details(a)}</span>
                {#if reason}<span class="reason">{reason}</span>{/if}
              </div>
            </div>
            <div class="pick">
              {#if reason}
                <button type="button" disabled title={reason}>add</button>
              {:else if hasRoomAtPlayhead}
                <button type="button" class="primary" disabled={busy} onclick={() => onpick(a, 'playhead')}>add</button>
                <button type="button" disabled={busy} onclick={() => onpick(a, 'end')}>at end</button>
              {:else}
                <button type="button" class="primary" disabled={busy} onclick={() => onpick(a, 'end')}>add at end</button>
              {/if}
            </div>
          </li>
        {:else}
          <li class="empty">No uploaded media yet. Upload a video or audio file above.</li>
        {/each}
      </ul>
    {/if}

    <div class="actions">
      <button type="button" onclick={onclose} disabled={busy}>close</button>
    </div>
  </div>
</div>

<style>
  .scrim { position: fixed; inset: 0; background: rgba(0, 0, 0, .7); z-index: 100; display: flex; align-items: center; justify-content: center; }
  .dialog {
    background: #18181b; border: 1px solid var(--line-2); border-radius: 12px; padding: 1.25rem;
    width: min(92vw, 640px); max-height: 90vh; overflow: auto;
    box-shadow: 0 20px 40px rgba(0, 0, 0, .6); display: flex; flex-direction: column; gap: .85rem;
  }
  .head { display: flex; align-items: baseline; justify-content: space-between; gap: .75rem; flex-wrap: wrap; }
  .head-right { display: inline-flex; align-items: baseline; gap: .75rem; flex-wrap: wrap; }
  .quota-readout { font-size: .72rem; color: var(--dim); }
  .quota-readout.warn { color: var(--amber); }
  h3 { font-size: 1rem; font-weight: 600; color: var(--text); margin: 0; }
  .manage { font-size: .74rem; color: var(--blue); text-decoration: none; }
  .manage:hover { text-decoration: underline; }
  .hint { color: var(--dim); font-size: .72rem; margin: 0; }
  .err { color: var(--red); font-size: .76rem; margin: 0; }

  .upload { display: flex; align-items: center; gap: .5rem; flex-wrap: wrap; padding-bottom: .75rem; border-bottom: 1px dashed var(--line); }
  .upload input[type='file'] { flex: 1; min-width: 12rem; max-width: 100%; font-size: .75rem; color: var(--muted); }
  .upload button { font-size: .74rem; padding: .24rem .6rem; }

  .assets { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: .4rem; }
  .assets li {
    display: flex; align-items: center; justify-content: space-between; gap: .75rem;
    padding: .5rem .65rem; border: 1px solid var(--line); border-radius: 8px;
  }
  .assets li.empty { border-style: dashed; color: var(--dim); font-size: .76rem; justify-content: center; }
  .lead { display: flex; align-items: center; gap: .65rem; min-width: 0; flex: 1; }
  .thumb {
    width: 48px; height: 30px; flex-shrink: 0; object-fit: cover; border-radius: 5px;
    border: 1px solid var(--line-2); background: #101012; display: block;
  }
  .thumb-placeholder {
    display: inline-flex; align-items: center; justify-content: center;
    color: var(--dim); font-size: .75rem;
  }
  .info { display: flex; flex-direction: column; gap: .18rem; min-width: 0; }
  .top { display: flex; align-items: center; gap: .45rem; flex-wrap: wrap; }
  .name { color: var(--text); font-size: .8rem; font-weight: 500; overflow-wrap: anywhere; }
  .meta { color: var(--dim); font-size: .7rem; }
  .reason { color: var(--amber); font-size: .7rem; }
  .pick { display: flex; align-items: center; gap: .35rem; flex-shrink: 0; }
  .pick button { font-size: .72rem; padding: .22rem .55rem; }
  .actions { display: flex; justify-content: flex-end; gap: .5rem; }
</style>
