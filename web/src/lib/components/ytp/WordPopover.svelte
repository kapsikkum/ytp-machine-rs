<script lang="ts">
  import { onDestroy, onMount, tick } from 'svelte';
  import { api, errorText, type WordClipChoice } from '#lib/api.ts';
  import {
    EMPH,
    FX_SLIDERS,
    GLITCHES,
    GLITCH_LABEL,
    NOTE_SLIDER,
    editTokInText,
    tokAt,
    type FxSliderDef
  } from '#lib/ytp/options.ts';

  let {
    text = $bindable(),
    sel,
    anchor,
    corpusName,
    voices,
    tuned,
    onSelectSentence,
    onClose
  }: {
    text: string;
    sel: number[];
    anchor: HTMLElement | null;
    corpusName: string;
    voices: string[];
    tuned: boolean;
    onSelectSentence: (ti: number) => void;
    onClose: () => void;
  } = $props();

  let popEl = $state<HTMLDivElement>();
  let audioEl = $state<HTMLAudioElement>();
  let pos = $state({ left: 16, top: 80 });

  const ti = $derived(sel[0] ?? 0);
  const many = $derived(sel.length > 1);
  const primaryTok = $derived(tokAt(text, ti));
  const titleText = $derived(
    many
      ? `${sel.length} words: ${sel.map((k) => tokAt(text, k).base.replace(/[~*]/g, '')).join(' ')}`
      : primaryTok.base.replace(/[~*]/g, '')
  );
  const isNamedNote = $derived(/^[A-Ga-g]/.test(primaryTok.note ?? ''));
  const rows = $derived<FxSliderDef[]>(
    tuned && !isNamedNote ? [...FX_SLIDERS, NOTE_SLIDER] : FX_SLIDERS
  );
  const isReversed = $derived(/^~.+~$/.test(primaryTok.base));

  function sliderValue(r: FxSliderDef): number {
    if (r.key === 'note') {
      const n = Number(primaryTok.note ?? 0);
      return Number.isFinite(n) ? n : 0;
    }
    const raw = primaryTok.fx[r.key];
    return typeof raw === 'number' && Number.isFinite(raw) ? raw : r.neutral;
  }

  function pct(r: FxSliderDef, v: number): string {
    return `${((v - r.min) / (r.max - r.min)) * 100}%`;
  }

  function updateTokens(change: Parameters<typeof editTokInText>[2]) {
    text = editTokInText(text, sel, change);
  }

  function onSliderInput(r: FxSliderDef, rawVal: string) {
    const v = Number(rawVal);
    updateTokens((tok) => {
      if (r.key === 'note') {
        tok.note = v ? `${v > 0 ? '+' : ''}${v}` : null;
      } else {
        tok.fx[r.key] = v === r.neutral ? undefined : v;
      }
    });
  }

  function resetTokens() {
    updateTokens((tok) => {
      tok.fx = {};
      tok.note = null;
      tok.base = tok.base.replace(/^~(.+)~$/, '$1');
    });
  }

  function toggleGlitch(g: string) {
    const nextOn = !primaryTok.fx[g];
    updateTokens((tok) => {
      tok.fx[g] = nextOn || undefined;
    });
  }

  function toggleSkip() {
    const nextOn = !primaryTok.fx.skip;
    updateTokens((tok) => {
      tok.fx.skip = nextOn || undefined;
    });
  }

  function onSayInput(raw: string) {
    const clean = raw.trim().replace(/\s+/g, '').replace(/[^\w.\-]/g, '');
    updateTokens((tok) => {
      tok.fx.say = clean || undefined;
    });
  }

  function onPronInput(raw: string) {
    const clean = raw
      .replace(/[\s,]+/g, '-')
      .replace(/[^\w\-]/g, '')
      .toUpperCase();
    updateTokens((tok) => {
      tok.fx.pron = clean || undefined;
    });
  }

  function onPronBlur() {
    const cur = String(primaryTok.fx.pron ?? '').replace(/^-+|-+$/g, '');
    if (cur !== String(primaryTok.fx.pron ?? '')) {
      updateTokens((tok) => {
        tok.fx.pron = cur || undefined;
      });
    }
  }

  // ── Per-word recording picker ──────────────────────────────────────────────
  const clipCache = new Map<string, { corpus: string; clips: WordClipChoice[] }>();
  let clipLoading = $state(false);
  let clipError = $state('');
  let clipResult = $state<{ corpus: string; clips: WordClipChoice[] } | null>(null);
  let playingClipId = $state<number | null>(null);
  let clipStopAt = 0;

  const targetVoice = $derived(String(primaryTok.fx.v || corpusName || ''));
  const cleanWord = $derived(
    primaryTok.base
      .replace(/[~*]/g, '')
      .replace(/[^\w']/g, '')
      .toLowerCase()
  );

  function mmss(s: number): string {
    const m = Math.floor(s / 60);
    const rem = (s % 60).toFixed(1).padStart(4, '0');
    return `${m}:${rem}`;
  }

  $effect(() => {
    const voice = targetVoice;
    const word = cleanWord;
    if (many || !voice || !word) {
      clipResult = null;
      clipError = '';
      clipLoading = false;
      return;
    }
    const key = `${voice}:${word}`;
    const cached = clipCache.get(key);
    if (cached) {
      clipResult = cached;
      clipError = '';
      clipLoading = false;
      return;
    }

    const ctrl = new AbortController();
    clipLoading = true;
    clipError = '';
    void (async () => {
      try {
        const res = await api.corpora.clipsForWord(voice, word, ctrl.signal);
        if (ctrl.signal.aborted) return;
        const entry = { corpus: res.corpus || voice, clips: res.clips || [] };
        clipCache.set(key, entry);
        clipResult = entry;
      } catch (e) {
        if (e instanceof DOMException && e.name === 'AbortError') return;
        clipError = errorText(e);
        clipResult = null;
      } finally {
        if (!ctrl.signal.aborted) clipLoading = false;
      }
    })();

    return () => ctrl.abort();
  });

  function playClip(c: WordClipChoice, corpus: string) {
    if (!audioEl) return;
    const src = api.corpora.mediaUrl(corpus, c.source_id);
    clipStopAt = c.end + 0.03;
    playingClipId = c.id;
    const go = () => {
      if (!audioEl) return;
      audioEl.currentTime = Math.max(0, c.start);
      void audioEl.play().catch(() => {
        playingClipId = null;
      });
    };
    if (audioEl.dataset.src !== src) {
      audioEl.dataset.src = src;
      audioEl.src = src;
      audioEl.onloadedmetadata = go;
      audioEl.load();
    } else {
      go();
    }
  }

  function onAudioTimeUpdate() {
    if (!audioEl || playingClipId === null) return;
    if (audioEl.currentTime >= clipStopAt) {
      audioEl.pause();
      playingClipId = null;
    }
  }

  async function reposition() {
    await tick();
    if (!anchor || !popEl) return;
    const r = anchor.getBoundingClientRect();
    const w = popEl.offsetWidth || 500;
    const left = Math.max(8, Math.min(window.scrollX + r.left, window.scrollX + document.documentElement.clientWidth - w - 8));
    const top = window.scrollY + r.bottom + 6;
    pos = { left, top };
  }

  $effect(() => {
    void anchor;
    void sel;
    void reposition();
  });

  onMount(() => {
    const onDocClick = (e: MouseEvent) => {
      const path = e.composedPath();
      const insidePop = popEl && path.includes(popEl);
      const onChip = path.some((n) => n instanceof Element && n.matches('.chip[data-ti]'));
      if (!insidePop && !onChip) onClose();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('click', onDocClick);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('click', onDocClick);
      document.removeEventListener('keydown', onKey);
    };
  });

  onDestroy(() => {
    if (audioEl) {
      audioEl.pause();
      audioEl.removeAttribute('src');
    }
  });
</script>

<div
  class="pop ytp-word-pop"
  bind:this={popEl}
  style="left:{pos.left}px;top:{pos.top}px"
  role="dialog"
  aria-label="Word effects"
>
  <div class="ph">
    <b class="title" title={titleText}>{titleText}</b>
    <button type="button" class="linkish" onclick={() => onSelectSentence(ti)}>whole sentence</button>
    <button type="button" class="linkish" onclick={resetTokens}>reset {many ? 'these' : 'this word'}</button>
  </div>

  {#if !many}
    <div class="hint" style="margin:-.2rem 0 .1rem">shift-click another word to edit a run of them together</div>
  {/if}

  <div class="sliders">
    {#each rows as r (r.key)}
      {@const val = sliderValue(r)}
      <label class="slider">
        <span class="name">{r.name}</span>
        <output>{r.fmt(val)}</output>
        <input
          type="range"
          min={r.min}
          max={r.max}
          step={r.step}
          value={val}
          style:--p={pct(r, val)}
          oninput={(e) => onSliderInput(r, e.currentTarget.value)}
        />
      </label>
    {/each}
  </div>

  {#if voices.length > 1}
    <div class="row">
      <span>voice</span>
      <select
        value={String(primaryTok.fx.v || '')}
        onchange={(e) => {
          const v = e.currentTarget.value;
          updateTokens((tok) => {
            tok.fx.v = v || undefined;
            tok.fx.clip = undefined;
          });
        }}
      >
        <option value="">{corpusName} (this one)</option>
        {#each voices.filter((v) => v !== corpusName) as v (v)}
          <option value={v}>{v}</option>
        {/each}
      </select>
    </div>
  {/if}

  <div class="row">
    <span>emphasis</span>
    <div class="seg">
      {#each EMPH as [label, v] (label)}
        <button
          type="button"
          class:on={(primaryTok.fx.emph ?? null) === v}
          onclick={() =>
            updateTokens((tok) => {
              tok.fx.emph = v ?? undefined;
            })}
        >
          {label}
        </button>
      {/each}
    </div>
  </div>

  <div class="toggles">
    <label class="switch">
      <input
        type="checkbox"
        checked={Boolean(primaryTok.fx.spell)}
        onchange={(e) => {
          const on = e.currentTarget.checked;
          updateTokens((tok) => {
            tok.fx.spell = on || undefined;
          });
        }}
      />
      <span class="track"></span>
      spell it out
    </label>
    <label class="switch">
      <input
        type="checkbox"
        checked={isReversed}
        onchange={(e) => {
          const on = e.currentTarget.checked;
          updateTokens((tok) => {
            tok.base = on ? `~${tok.base.replace(/^~|~$/g, '')}~` : tok.base.replace(/^~(.+)~$/, '$1');
          });
        }}
      />
      <span class="track"></span>
      backwards
    </label>
    <button
      type="button"
      class="skip-btn"
      class:on={Boolean(primaryTok.fx.skip)}
      aria-pressed={Boolean(primaryTok.fx.skip)}
      title="omit this word from output"
      onclick={toggleSkip}
    >
      skip word
    </button>
  </div>

  <div class="row">
    <span>say as</span>
    <input
      type="text"
      class="fx-input"
      placeholder="say different word…"
      value={String(primaryTok.fx.say ?? '')}
      oninput={(e) => onSayInput(e.currentTarget.value)}
    />
  </div>

  <div class="row">
    <span>phonemes</span>
    <input
      type="text"
      class="fx-input"
      placeholder="R-IY-B-IH-L-T"
      value={String(primaryTok.fx.pron ?? '')}
      oninput={(e) => onPronInput(e.currentTarget.value)}
      onblur={onPronBlur}
    />
  </div>

  <div>
    <div class="section-label" style="margin:.1rem 0 .4rem">glitch</div>
    <div class="glitches">
      {#each GLITCHES as g (g)}
        <button type="button" class:on={Boolean(primaryTok.fx[g])} onclick={() => toggleGlitch(g)}>
          {GLITCH_LABEL[g] || g}
        </button>
      {/each}
    </div>
  </div>

  {#if !many}
    <div>
      <div class="section-label" style="margin:.1rem 0 .4rem">recording</div>
      <audio hidden bind:this={audioEl} ontimeupdate={onAudioTimeUpdate} onended={() => (playingClipId = null)}></audio>
      <div class="clips">
        {#if clipLoading}
          <div class="hint">loading the recordings…</div>
        {:else if clipError}
          <div class="hint">{clipError}</div>
        {:else if !clipResult || clipResult.clips.length === 0}
          <div class="hint">No recording of this word — it is built from pieces of others.</div>
        {:else}
          <button
            type="button"
            class="clip"
            class:on={!primaryTok.fx.clip}
            onclick={() =>
              updateTokens((tok) => {
                tok.fx.clip = undefined;
              })}
          >
            <span></span>
            <span class="src">let it choose</span>
            <span class="meta">{clipResult.clips.length} recordings</span>
          </button>
          {#each clipResult.clips as c (c.id)}
            <div
              role="button"
              tabindex="0"
              class="clip"
              class:on={primaryTok.fx.clip === c.id}
              onclick={() =>
                updateTokens((tok) => {
                  tok.fx.clip = c.id;
                })}
              onkeydown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  e.preventDefault();
                  updateTokens((tok) => {
                    tok.fx.clip = c.id;
                  });
                }
              }}
            >
              <button
                type="button"
                class="play"
                title="hear it"
                onclick={(e) => {
                  e.stopPropagation();
                  if (clipResult) playClip(c, clipResult.corpus);
                }}
              >
                {playingClipId === c.id ? '❚❚' : '▶'}
              </button>
              <span class="src" title={c.source}>{c.source}</span>
              <span class="meta">
                at {mmss(c.start)} · {Math.round((c.end - c.start) * 1000)} ms{c.clean ? ' · clean' : ''}{c.score
                  ? ` · ${c.score > 0 ? '▲' : '▼'}${Math.abs(c.score)}`
                  : ''}{c.reports ? ` · ✂${c.reports}` : ''}{c.vetoed ? ' · turned down' : ''}
              </span>
            </div>
          {/each}
        {/if}
      </div>
    </div>
  {/if}
</div>

<style>
  .pop {
    position: absolute;
    z-index: 60;
    width: 34rem;
    max-width: calc(100vw - 2rem);
    background: var(--surface);
    border: 1px solid var(--line-2);
    border-radius: 10px;
    box-shadow: 0 12px 40px rgba(0, 0, 0, .55);
    padding: .9rem 1rem;
    display: flex;
    flex-direction: column;
    gap: .85rem;
  }
  .ph { color: var(--text); font-size: .8rem; display: flex; justify-content: space-between; align-items: center; gap: .5rem; }
  .ph .title { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .sliders { display: grid; grid-template-columns: repeat(auto-fit, minmax(14rem, 1fr)); gap: .8rem 1.2rem; }
  .slider { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: .3rem .5rem; align-items: center; }
  .slider .name { color: var(--muted); font-size: .74rem; white-space: nowrap; }
  .slider output { color: var(--text); font-size: .74rem; font-variant-numeric: tabular-nums; text-align: right; white-space: nowrap; }
  .slider input { grid-column: 1 / -1; }
  .row { display: grid; grid-template-columns: 5.2rem 1fr; align-items: center; gap: .5rem; }
  .row > span { color: var(--dim); font-size: .7rem; }
  .seg { display: flex; flex-wrap: wrap; gap: .25rem; }
  .seg button { padding: .22rem .5rem; font-size: .7rem; border-radius: 999px; color: var(--muted); }
  .seg button.on { background: var(--yellow); border-color: var(--yellow); color: #000; }
  .toggles { display: flex; flex-wrap: wrap; align-items: center; gap: .6rem 1.2rem; }
  .skip-btn { padding: .22rem .55rem; font-size: .72rem; border-radius: 999px; color: var(--muted); margin-left: auto; }
  .skip-btn.on { background: var(--yellow); border-color: var(--yellow); color: #000; }
  .fx-input { width: 100%; font-size: .75rem; padding: .26rem .5rem; }
  .glitches { display: flex; flex-wrap: wrap; gap: .3rem; }
  .glitches button { padding: .2rem .5rem; font-size: .72rem; border-radius: 999px; }
  .glitches button.on { border-color: var(--yellow); color: var(--yellow); }
  .clips { display: flex; flex-direction: column; gap: .25rem; max-height: 13rem; overflow-y: auto; }
  .clip {
    display: grid;
    grid-template-columns: 1.6rem 1fr auto;
    gap: .5rem;
    align-items: center;
    padding: .3rem .45rem;
    border-radius: 7px;
    border: 1px solid var(--line-2);
    background: var(--raised);
    text-align: left;
    cursor: pointer;
    font-size: .75rem;
  }
  .clip:hover { border-color: #4a4a52; }
  .clip.on { border-color: var(--yellow); }
  .clip .src { color: var(--text); font-size: .72rem; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .clip .meta { color: var(--dim); font-size: .66rem; white-space: nowrap; }
  .clip .play { width: 1.6rem; height: 1.6rem; padding: 0; border-radius: 50%; font-size: .65rem; }
</style>
