<script lang="ts" module>
  export interface ResultWord {
    word: string;
    rawWord?: string;
    kind: 'found' | 'run' | 'spliced' | 'missing';
    start?: number;
    end?: number;
    clips?: number[];
    approx?: boolean;
    voice?: string;
  }
</script>

<script lang="ts">
  import { onDestroy, onMount, tick } from 'svelte';
  import { api, errorText } from '#lib/api.ts';
  import ExportDialog from '#lib/components/ExportDialog.svelte';
  import { BOUNDARY_FAULTS, downloadName } from '#lib/ytp/options.ts';

  let {
    src,
    text = '',
    corpus = '',
    activeCorpus = '',
    seed = '',
    words = [],
    summary = '',
    onagain,
    onsame,
    onstatus,
    onmissing
  }: {
    src: string;
    text?: string;
    corpus?: string;
    activeCorpus?: string;
    seed?: string;
    words?: ResultWord[];
    summary?: string;
    onagain?: () => void;
    onsame?: () => void;
    onstatus?: (msg: string, isErr?: boolean) => void;
    onmissing?: (url: string) => void;
  } = $props();

  let video = $state<HTMLVideoElement>();
  let nowIdx = $state(-1);
  let exporting = $state(false);
  let votes = $state<Record<number, number>>({});
  let reported = $state<Record<number, boolean>>({});

  // Boundary report popover state
  let reportIdx = $state<number | null>(null);
  let reportPopEl = $state<HTMLDivElement>();
  let reportPos = $state({ left: 16, top: 80 });
  let reportMessage = $state('');
  let reportError = $state(false);
  let reportCloseTimer: number | null = null;

  const jobId = $derived.by(() => {
    const m = /\/jobs\/([^/]+)\/result/.exec(src);
    return m ? decodeURIComponent(m[1]) : null;
  });
  const dlName = $derived(downloadName(text, src, jobId));

  const TITLES: Record<ResultWord['kind'], string> = {
    run: 'part of a phrase the voice really said',
    found: 'a recording of this word',
    spliced: 'built from pieces of other words',
    missing: 'not something this voice can say'
  };

  function wordTitle(w: ResultWord): string {
    let t = w.approx ? 'approximated — a sound was swapped, dropped, or guessed' : TITLES[w.kind];
    if (w.voice) t += ` · said by ${w.voice}`;
    return t;
  }

  function jump(w: ResultWord) {
    if (video && w.kind !== 'missing' && w.start !== undefined) {
      video.currentTime = w.start + 0.001;
      void video.play().catch(() => {});
    }
  }

  function lightWord() {
    if (!video) return;
    if (video.paused) {
      nowIdx = -1;
      return;
    }
    const t = video.currentTime;
    let idx = -1;
    for (let i = 0; i < words.length; i++) {
      const w = words[i];
      if (w.start === undefined) continue;
      const end = w.end ?? words[i + 1]?.start ?? w.start + 0.35;
      if (t >= w.start && t < end + 0.04) {
        idx = i;
        break;
      }
    }
    nowIdx = idx;
  }

  let rafId = 0;
  function startLoop() {
    if (rafId) return;
    const step = () => {
      lightWord();
      if (video && !video.paused) {
        rafId = requestAnimationFrame(step);
      } else {
        rafId = 0;
      }
    };
    rafId = requestAnimationFrame(step);
  }

  // Video error & transient retry logic matching index.html
  let retries = 0;
  let retryFor = '';
  let videoSrc = $state('');
  $effect(() => {
    videoSrc = src;
    retries = 0;
  });

  async function onVideoError() {
    if (!video || !src) return;
    const at = video.currentTime;
    const wasPlaying = !video.paused || at > 0;
    try {
      const head = await fetch(src, { method: 'HEAD', cache: 'no-store' });
      if (head.status === 404) {
        onstatus?.('That video is no longer on the server.', true);
        onmissing?.(src);
        return;
      }
    } catch {
      /* continue to retry check */
    }
    const code = video.error?.code;
    if (code === 3 || code === 4) {
      onstatus?.('This video will not play in this browser. Try making it again.', true);
      return;
    }
    if (retryFor !== src) {
      retryFor = src;
      retries = 0;
    }
    if (++retries > 3) {
      onstatus?.('The video keeps dropping out. Try again in a moment.', true);
      return;
    }
    window.setTimeout(() => {
      videoSrc = `${src}${src.includes('?') ? '&' : '?'}r=${Date.now()}`;
      if (video) {
        video.addEventListener(
          'loadedmetadata',
          () => {
            if (!video) return;
            video.currentTime = at;
            if (wasPlaying) void video.play().catch(() => {});
          },
          { once: true }
        );
      }
    }, 1000 * retries);
  }

  async function vote(i: number, w: ResultWord, dir: 1 | -1) {
    if (!corpus || !w.clips?.length) return;
    const cur = votes[i] ?? 0;
    const next = cur === dir ? 0 : dir;
    try {
      await api.corpora.rateClip(corpus, w.rawWord ?? w.word, w.clips, next);
      votes = { ...votes, [i]: next };
    } catch (e) {
      onstatus?.(errorText(e), true);
    }
  }

  async function openReport(e: MouseEvent, i: number) {
    e.stopPropagation();
    const btn = e.currentTarget as HTMLElement;
    reportIdx = i;
    reportMessage = '';
    reportError = false;
    if (reportCloseTimer !== null) {
      window.clearTimeout(reportCloseTimer);
      reportCloseTimer = null;
    }
    await tick();
    const r = btn.getBoundingClientRect();
    const popW = reportPopEl?.offsetWidth ?? 360;
    reportPos = {
      left: Math.max(8, Math.min(window.scrollX + r.left, window.scrollX + document.documentElement.clientWidth - popW - 8)),
      top: window.scrollY + r.bottom + 6
    };
  }

  async function sendReport(fault: string) {
    if (reportIdx === null) return;
    const i = reportIdx;
    const w = words[i];
    if (!w || !corpus || !w.clips?.length) return;
    try {
      await api.corpora.reportBoundary(corpus, w.clips[0], fault, w.rawWord ?? w.word);
      reportMessage = `Thanks — ${w.rawWord ?? w.word} reported as ${fault}. That clip will be used less, and it is flagged in the corpus editor.`;
      reportError = false;
      reported = { ...reported, [i]: true };
      reportCloseTimer = window.setTimeout(() => {
        reportIdx = null;
        reportMessage = '';
      }, 1800);
    } catch (e) {
      reportMessage = errorText(e);
      reportError = true;
    }
  }

  function inspectHref(w: ResultWord): string | null {
    const raw = w.rawWord ?? w.word;
    const first = Array.isArray(w.clips) ? w.clips[0] : null;
    if (w.kind === 'spliced' || w.approx) return `/splice?word=${encodeURIComponent(raw)}`;
    if (first) return `/editor?clip=${first}&word=${encodeURIComponent(raw)}`;
    return null;
  }

  onMount(() => {
    const onDocClick = (e: MouseEvent) => {
      if (reportIdx === null) return;
      const path = e.composedPath();
      if (reportPopEl && path.includes(reportPopEl)) return;
      if (path.some((n) => n instanceof Element && n.closest('.word .acts'))) return;
      reportIdx = null;
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') reportIdx = null;
    };
    document.addEventListener('click', onDocClick);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('click', onDocClick);
      document.removeEventListener('keydown', onKey);
    };
  });

  onDestroy(() => {
    if (rafId) cancelAnimationFrame(rafId);
    if (reportCloseTimer !== null) window.clearTimeout(reportCloseTimer);
  });
</script>

<section class="card result">
  <!-- svelte-ignore a11y_media_has_caption -->
  <video
    bind:this={video}
    src={videoSrc}
    controls
    playsinline
    autoplay
    onplay={startLoop}
    ontimeupdate={lightWord}
    onpause={lightWord}
    onseeked={lightWord}
    onerror={onVideoError}
  ></video>

  <div class="words">
    {#each words as w, i (i)}
      {@const canAct = w.kind !== 'missing' && !w.voice && Boolean(corpus) && (!activeCorpus || corpus === activeCorpus)}
      {@const href = canAct ? inspectHref(w) : null}
      {@const voteVal = votes[i] ?? 0}
      {#if w.kind === 'missing'}
        <span class="word missing" title={wordTitle(w)}>
          <span>{w.word}</span>
        </span>
      {:else}
        <span
          role="button"
          tabindex="0"
          class="word {w.kind}"
          class:approx={Boolean(w.approx)}
          class:now={nowIdx === i}
          class:voted-down={voteVal < 0}
          title={wordTitle(w)}
          onclick={() => jump(w)}
          onkeydown={(e) => {
            if (e.key === 'Enter' || e.key === ' ') {
              e.preventDefault();
              jump(w);
            }
          }}
        >
          <span>{w.word}</span>
          {#if canAct && (href || (w.clips && w.clips.length > 0))}
            <span class="acts">
              {#if href}
                <a
                  {href}
                  target="_blank"
                  rel="noopener"
                  title={w.kind === 'spliced' || w.approx ? 'see how this word is built' : 'open this clip in the corpus editor'}
                  onclick={(e) => e.stopPropagation()}
                >
                  ↗
                </a>
              {/if}
              {#if w.clips && w.clips.length > 0}
                <button
                  type="button"
                  class:on={voteVal > 0}
                  title="use these clips more for this word"
                  aria-label="Upvote {w.word}"
                  onclick={(e) => {
                    e.stopPropagation();
                    void vote(i, w, 1);
                  }}
                >
                  ▲
                </button>
                <button
                  type="button"
                  class:on={voteVal < 0}
                  title="use these clips less for this word"
                  aria-label="Downvote {w.word}"
                  onclick={(e) => {
                    e.stopPropagation();
                    void vote(i, w, -1);
                  }}
                >
                  ▼
                </button>
                <button
                  type="button"
                  class:on={Boolean(reported[i])}
                  title="this word is cut in the wrong place"
                  aria-label="Report where {w.word} is cut"
                  onclick={(e) => void openReport(e, i)}
                >
                  ✂
                </button>
              {/if}
            </span>
          {/if}
        </span>
      {/if}
    {/each}
  </div>

  <div class="legend">
    <span><i style="background:var(--blue)"></i>real phrase</span>
    <span><i style="background:var(--green)"></i>clip</span>
    <span><i style="background:var(--amber)"></i>spliced</span>
    <span><i style="background:var(--red)"></i>missing</span>
    <span>click a word to jump to it</span>
  </div>

  <div class="result-bar">
    <span class="summary">{summary}</span>
    <div class="acts2">
      {#if seed && onsame}
        <button
          type="button"
          class="btn"
          title="This exact video again, same takes and same chaos, with the settings as they are now"
          onclick={onsame}
        >
          ⟲ same
        </button>
      {/if}
      {#if onagain}<button type="button" class="btn" title="Same words, picked again" onclick={onagain}>↻ again</button>{/if}
      {#if jobId}<button type="button" class="btn" title="Re-encode this video with another preset" onclick={() => (exporting = true)}>⇥ export…</button>{/if}
      <a class="btn primary" href={src} download={dlName}>⤓ download</a>
    </div>
  </div>
</section>

{#if reportIdx !== null && words[reportIdx]}
  {@const rw = words[reportIdx]}
  <div class="report-pop" bind:this={reportPopEl} style="left:{reportPos.left}px;top:{reportPos.top}px" role="dialog" aria-label="Report boundary fault">
    {#if reportMessage}
      <div class="ph" class:err={reportError}>{reportMessage}</div>
    {:else}
      <div class="ph"><b>{rw.rawWord ?? rw.word}</b> is cut wrong:</div>
      <div class="kinds">
        {#each BOUNDARY_FAULTS as [fault, why] (fault)}
          <button type="button" title={why} onclick={() => void sendReport(fault)}>
            {fault} <span class="hint">— {why}</span>
          </button>
        {/each}
      </div>
    {/if}
  </div>
{/if}

{#if exporting && jobId}
  <ExportDialog job_id={jobId} onclose={() => (exporting = false)} />
{/if}

<style>
  .result { padding: .75rem; overflow: visible; animation: rise .35s var(--ease); }
  @keyframes rise { from { transform: translateY(8px); opacity: 0; } to { transform: none; opacity: 1; } }
  video { display: block; width: 100%; border-radius: 8px; background: #000; aspect-ratio: 16 / 9; }
  .words { display: flex; flex-wrap: wrap; gap: .3rem; padding: .8rem .15rem .2rem; }
  .word {
    position: relative; display: inline-flex; align-items: center; gap: .25rem;
    font-size: .8rem; padding: .28rem .55rem; border-radius: 7px; cursor: pointer;
    border: 1px solid var(--line-2); background: var(--raised); color: var(--muted);
    transition: transform .12s var(--ease), background .15s, color .15s, border-color .15s, box-shadow .15s;
  }
  .word:hover:not(.missing) { transform: translateY(-1px); }
  .word.found { color: var(--green); border-color: #1d4d39; }
  .word.run { color: var(--blue); border-color: #164560; }
  .word.spliced { color: var(--amber); border-color: #5a4210; }
  .word.spliced.approx { border-style: dashed; }
  .word.missing { color: var(--red); border-color: #5a1f1f; cursor: default; opacity: 1; }
  .word.now { background: var(--yellow); color: #000; border-color: var(--yellow); box-shadow: 0 0 0 3px rgba(255, 229, 0, .15); }
  .word.voted-down { opacity: .55; }

  .word .acts {
    position: absolute; bottom: calc(100% - 3px); left: 50%; transform: translateX(-50%); z-index: 5;
    display: inline-flex; gap: .15rem; padding: .2rem .35rem; border-radius: 7px;
    background: var(--surface); border: 1px solid var(--line-2); box-shadow: 0 6px 18px rgba(0, 0, 0, .45);
    opacity: 0; pointer-events: none; transition: opacity .12s;
  }
  .word:hover .acts, .word:focus-visible .acts, .word .acts:focus-within { opacity: 1; pointer-events: auto; }
  .word .acts > * {
    background: none; border: none; cursor: pointer; font-size: .72rem; line-height: 1; padding: 0 .14rem;
    color: inherit; text-decoration: none; opacity: .65;
  }
  .word .acts > *:hover, .word .acts .on { opacity: 1; }
  @media (hover: none) { .word:focus .acts { opacity: 1; pointer-events: auto; } }

  .report-pop {
    position: absolute; z-index: 65; width: 24rem; max-width: calc(100vw - 2rem);
    background: var(--surface); border: 1px solid var(--line-2); border-radius: 10px;
    box-shadow: 0 12px 40px rgba(0, 0, 0, .55); padding: .75rem .85rem;
    display: flex; flex-direction: column; gap: .5rem;
  }
  .report-pop .ph { color: var(--text); font-size: .8rem; }
  .report-pop .kinds { display: flex; flex-direction: column; gap: .3rem; }
  .report-pop .kinds button { justify-content: flex-start; font-size: .75rem; white-space: normal; text-align: left; }

  .result-bar { display: flex; align-items: center; justify-content: space-between; gap: .6rem; flex-wrap: wrap; padding: .6rem .15rem .1rem; }
  .summary { color: var(--dim); font-size: .74rem; }
  .acts2 { display: flex; gap: .4rem; flex-wrap: wrap; }
  .legend { display: flex; flex-wrap: wrap; gap: .8rem; padding: .3rem .15rem 0; color: var(--dim); font-size: .68rem; }
  .legend i { display: inline-block; width: 7px; height: 7px; border-radius: 50%; margin-right: .3rem; vertical-align: middle; }
</style>
