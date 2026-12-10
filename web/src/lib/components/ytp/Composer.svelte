<script lang="ts">
  import { onDestroy, onMount, tick, type Snippet } from 'svelte';
  import { api } from '#lib/api.ts';
  import {
    hasCustomTweaks,
    isTuned,
    previewChips,
    sentenceSpan,
    spanRange,
    splitTok,
    type Options
  } from '#lib/ytp/options.ts';
  import Tweaks from './Tweaks.svelte';
  import WordPopover from './WordPopover.svelte';

  interface SuggestItem {
    word: string;
    kind: 'phrase' | 'vocab';
    meta: string;
  }

  let {
    text = $bindable(),
    opts = $bindable(),
    captions = $bindable(),
    tweaksOpen = $bindable(),
    busy = false,
    status = '',
    statusError = false,
    progress = null,
    corpusName = '',
    voices = [],
    vocab = null,
    noises = {},
    onsubmit,
    actions
  }: {
    text: string;
    opts: Options;
    captions: boolean;
    tweaksOpen: boolean;
    busy?: boolean;
    status?: string;
    statusError?: boolean;
    /** 0..1, or null for none; -1 for indeterminate */
    progress?: number | null;
    corpusName?: string;
    voices?: string[];
    vocab?: Record<string, number> | null;
    noises?: Record<string, number>;
    onsubmit: () => void;
    actions?: Snippet;
  } = $props();

  let textarea = $state<HTMLTextAreaElement>();
  let chipsEl = $state<HTMLDivElement>();
  let focused = $state(false);
  let pressing = false;
  let foldLater = false;
  let foldTimer: number | null = null;
  let folded = $state(false);

  const MARKUP = /[{^~]/;
  const tuned = $derived(isTuned(opts));
  const changed = $derived(hasCustomTweaks(opts));
  const chips = $derived(previewChips(text, vocab, noises));

  const MAX_CHIPS = 60;
  let showAll = $state(false);
  const shownChips = $derived(showAll ? chips : chips.slice(0, MAX_CHIPS));

  const spliceCount = $derived(chips.filter((c) => c.cls === 'splice').length);
  const etaSecs = $derived(Math.round(chips.length * 0.15 + spliceCount * 1.6));
  const etaLabel = $derived(
    etaSecs < 5 ? 'a moment' : etaSecs < 90 ? `~${etaSecs}s` : `~${Math.round(etaSecs / 60)} min`
  );

  let showAllNoises = $state(false);
  const sortedNoises = $derived(Object.entries(noises).sort((a, b) => b[1] - a[1]));
  const shownNoises = $derived(showAllNoises ? sortedNoises : sortedNoises.slice(0, 5));

  // ── Folded markup view ─────────────────────────────────────────────────────
  interface FoldPart {
    key: number;
    isSpace: boolean;
    raw: string;
    end: number;
    marked: boolean;
    voiced: boolean;
    title: string;
    label: string;
    rev: boolean;
    hasNote: boolean;
    hasFx: boolean;
    punct: string;
  }

  const foldParts = $derived.by<FoldPart[]>(() => {
    let at = 0;
    return text.split(/(\s+)/).map((part, key) => {
      at += part.length;
      if (key % 2 || !part) {
        return { key, isSpace: true, raw: part, end: at, marked: false, voiced: false, title: '', label: part, rev: false, hasNote: false, hasFx: false, punct: '' };
      }
      const t = splitTok(part);
      const rev = /^~.+~$/.test(t.base);
      const fxList = Object.entries(t.fx).filter(([, x]) => x !== undefined && x !== null && x !== false);
      const marked = fxList.length > 0 || !!t.note || rev;
      if (!marked) {
        return { key, isSpace: false, raw: part, end: at, marked: false, voiced: false, title: '', label: part, rev: false, hasNote: false, hasFx: false, punct: '' };
      }
      const title = [
        ...fxList.map(([k, x]) => (x === true ? k : k === 'v' || k === 'voice' ? `said by ${x}` : `${k} ${x}`)),
        ...(t.note ? [`note ${t.note}`] : []),
        ...(rev ? ['backwards'] : [])
      ].join(', ');
      return {
        key,
        isSpace: false,
        raw: part,
        end: at,
        marked: true,
        voiced: Boolean(t.fx.v || t.fx.voice),
        title,
        label: t.base.replace(/^~(.+)~$/, '$1'),
        rev,
        hasNote: Boolean(t.note),
        hasFx: fxList.length > 0,
        punct: t.punct
      };
    });
  });

  function updateFold() {
    folded = !focused && MARKUP.test(text);
    if (!folded) grow();
  }

  $effect(() => {
    void text;
    if (!focused) folded = MARKUP.test(text);
    else grow();
  });

  async function unfold(pos = text.length) {
    folded = false;
    focused = true;
    await tick();
    if (!textarea) return;
    grow();
    textarea.focus();
    const p = Math.max(0, Math.min(text.length, pos));
    textarea.setSelectionRange(p, p);
  }

  function grow() {
    if (!textarea) return;
    textarea.style.height = 'auto';
    textarea.style.height = Math.min(textarea.scrollHeight, window.innerHeight * 0.5) + 'px';
  }

  // ── Autocomplete suggestions (/suggest, 140ms debounce) ────────────────────
  let suggestItems = $state<SuggestItem[]>([]);
  let suggestOpen = $state(false);
  let suggestActive = $state(-1);
  let suggestTimer: number | null = null;
  let suggestAbort: AbortController | null = null;
  let suggestSeq = 0;

  function caretParts() {
    const pos = textarea?.selectionStart ?? text.length;
    const before = text.slice(0, pos);
    const partial = (before.match(/[^\s]*$/) || [''])[0];
    return {
      context: before.slice(0, before.length - partial.length),
      partial,
      start: pos - partial.length,
      pos
    };
  }

  function closeSuggest() {
    ++suggestSeq;
    if (suggestTimer !== null) {
      window.clearTimeout(suggestTimer);
      suggestTimer = null;
    }
    suggestAbort?.abort();
    suggestAbort = null;
    suggestOpen = false;
    suggestItems = [];
    suggestActive = -1;
  }

  function queueSuggest() {
    ++suggestSeq;
    if (suggestTimer !== null) window.clearTimeout(suggestTimer);
    suggestAbort?.abort();
    suggestTimer = window.setTimeout(() => void fetchSuggest(), 140);
  }

  async function fetchSuggest() {
    if (!focused || !corpusName) return;
    const { context, partial } = caretParts();
    const prefix = partial.replace(/[^\w]/g, '').toLowerCase();
    if (!prefix && !context.trim()) {
      closeSuggest();
      return;
    }
    const seq = ++suggestSeq;
    const ctrl = new AbortController();
    suggestAbort = ctrl;
    try {
      const r = await api.corpora.suggest(corpusName, context.trim(), prefix, 8, ctrl.signal);
      if (seq !== suggestSeq || !focused || ctrl.signal.aborted) return;
      const items: SuggestItem[] = [
        ...(r.continuations || []).map((c) => ({ word: c.word, kind: 'phrase' as const, meta: `said next ×${c.sources}` })),
        ...(r.words || []).map((w) => ({ word: w.word, kind: 'vocab' as const, meta: `${w.clips} clip${w.clips > 1 ? 's' : ''}` }))
      ].slice(0, 8);
      suggestItems = items;
      suggestActive = -1;
      suggestOpen = items.length > 0;
    } catch {
      if (seq === suggestSeq) closeSuggest();
    }
  }

  async function acceptSuggest(i: number) {
    const it = suggestItems[i];
    if (!it) return;
    const { start, pos } = caretParts();
    text = text.slice(0, start) + it.word + ' ' + text.slice(pos);
    const at = start + it.word.length + 1;
    closeSuggest();
    await tick();
    if (textarea) {
      textarea.focus();
      textarea.setSelectionRange(at, at);
      grow();
    }
  }

  async function insertAtCaret(token: string) {
    if (folded) await unfold();
    const at = textarea?.selectionStart ?? text.length;
    const before = text.slice(0, at);
    const after = text.slice(at);
    const lead = before && !/\s$/.test(before) ? ' ' : '';
    const tail = /^\s/.test(after) ? '' : ' ';
    text = before + lead + token + tail + after;
    const caret = (before + lead + token).length;
    await tick();
    if (textarea) {
      textarea.focus();
      textarea.setSelectionRange(caret, caret);
      grow();
    }
  }

  function keydown(e: KeyboardEvent) {
    if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      closeSuggest();
      if (text.trim() && !busy) onsubmit();
      return;
    }
    if (!suggestItems.length || !suggestOpen) return;
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      suggestActive = (suggestActive + 1) % suggestItems.length;
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      suggestActive = (suggestActive - 1 + suggestItems.length) % suggestItems.length;
    } else if (e.key === 'Tab') {
      e.preventDefault();
      void acceptSuggest(suggestActive >= 0 ? suggestActive : 0);
    } else if (e.key === 'Enter' && suggestActive >= 0) {
      e.preventDefault();
      void acceptSuggest(suggestActive);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      closeSuggest();
    }
  }

  // ── Floating word FX popover state ─────────────────────────────────────────
  let sel = $state<number[]>([]);
  let selAnchor = $state<number | null>(null);
  let popAnchorEl = $state<HTMLElement | null>(null);

  function clickChip(e: MouseEvent, ti: number) {
    const target = e.currentTarget as HTMLElement;
    if (e.shiftKey && selAnchor !== null) {
      sel = spanRange(selAnchor, ti);
    } else {
      sel = [ti];
      selAnchor = ti;
    }
    popAnchorEl = target;
  }

  function selectSentence(ti: number) {
    sel = sentenceSpan(text, ti);
    selAnchor = sel[0] ?? ti;
    const el = chipsEl?.querySelector<HTMLElement>(`.chip[data-ti="${ti}"]`);
    if (el) popAnchorEl = el;
  }

  function closePopover() {
    sel = [];
    popAnchorEl = null;
  }

  onMount(() => {
    const released = () => {
      pressing = false;
      if (foldLater) {
        foldLater = false;
        if (foldTimer !== null) {
          window.clearTimeout(foldTimer);
          foldTimer = null;
        }
        window.setTimeout(updateFold, 0);
      }
    };
    const onDown = () => {
      pressing = true;
    };
    const onWinBlur = (e: FocusEvent) => {
      if (e.target === window) released();
    };
    window.addEventListener('pointerdown', onDown, true);
    window.addEventListener('pointerup', released, true);
    window.addEventListener('pointercancel', released, true);
    window.addEventListener('blur', onWinBlur);
    return () => {
      window.removeEventListener('pointerdown', onDown, true);
      window.removeEventListener('pointerup', released, true);
      window.removeEventListener('pointercancel', released, true);
      window.removeEventListener('blur', onWinBlur);
    };
  });

  onDestroy(() => {
    closeSuggest();
    if (foldTimer !== null) window.clearTimeout(foldTimer);
  });
</script>

<section class="card composer">
  <form
    autocomplete="off"
    onsubmit={(e) => {
      e.preventDefault();
      if (text.trim() && !busy) onsubmit();
    }}
  >
    <div class="input-wrap">
      {#if !folded}
        <textarea
          id="text-input"
          bind:this={textarea}
          rows="2"
          spellcheck="false"
          aria-label="What should be said"
          placeholder="type something for the voice to say…"
          bind:value={text}
          onfocus={() => {
            focused = true;
            grow();
          }}
          onblur={() => {
            focused = false;
            window.setTimeout(closeSuggest, 150);
            if (!pressing) updateFold();
            else {
              foldLater = true;
              if (foldTimer !== null) window.clearTimeout(foldTimer);
              foldTimer = window.setTimeout(() => {
                foldLater = false;
                updateFold();
              }, 1000);
            }
          }}
          oninput={() => {
            grow();
            queueSuggest();
          }}
          onkeydown={keydown}
        ></textarea>
      {:else}
        <div
          id="text-view"
          tabindex="0"
          role="button"
          title="click to edit; words with effects are marked, hover one to see them"
          onclick={(e) => {
            const w = (e.target as HTMLElement).closest<HTMLElement>('[data-end]');
            void unfold(w ? Number(w.dataset.end) : text.length);
          }}
          onkeydown={(e) => {
            if (e.key === 'Enter' || e.key === ' ') {
              e.preventDefault();
              void unfold();
            }
          }}
        >
          {#each foldParts as p (p.key)}
            {#if p.isSpace}
              {p.raw}
            {:else if !p.marked}
              <span data-end={p.end}>{p.raw}</span>
            {:else}
              <span class="fxw" class:voiced={p.voiced} data-end={p.end} title={p.title}
                >{p.label}<sup>{p.rev ? '↺' : ''}{p.hasNote ? '♪' : ''}{p.hasFx ? '✦' : ''}</sup></span
              >{p.punct}
            {/if}
          {/each}
        </div>
      {/if}

      <div id="suggest-box" class:open={suggestOpen} role="listbox">
        {#each suggestItems as it, i (it.word + ':' + it.kind)}
          <div
            role="option"
            tabindex="-1"
            aria-selected={i === suggestActive}
            class="suggest-item {it.kind}"
            class:active={i === suggestActive}
            onmousedown={(e) => {
              e.preventDefault();
              void acceptSuggest(i);
            }}
          >
            <span>{it.word}</span>
            <span class="s-meta">{it.meta}</span>
          </div>
        {/each}
      </div>
    </div>

    <div class="chips" bind:this={chipsEl} aria-live="polite">
      {#each shownChips as c, i (i)}
        {@const fxTitle = c.fx
          ? Object.entries(c.fx)
              .filter(([, v]) => v !== undefined && v !== false)
              .map(([k, v]) => (v === true ? k : `${k} ${v}`))
              .join(', ')
          : ''}
        <button
          type="button"
          class="chip {c.cls}"
          class:sung={tuned}
          class:sel={sel.includes(c.ti)}
          data-ti={c.ti}
          title="{c.title} · click for pause, speed, pitch, volume, emphasis"
          onclick={(e) => clickChip(e, c.ti)}
        >
          {#if c.rev}<span class="mark">↺</span>{/if}{c.label}{#if c.held}<span class="mark">⟷</span>{/if}{#if tuned && c.note}<span class="note">♪{c.note}</span>{/if}{#if c.fx && (c.fx.v || c.fx.voice)}<span class="vo" title="said by {c.fx.v || c.fx.voice}">{String(c.fx.v || c.fx.voice).split(/[\s-]/)[0]}</span>{/if}{#if c.fx}<span class="fx" title={fxTitle}>✦</span>{/if}
        </button>
      {/each}
      {#if chips.length > MAX_CHIPS}
        <button type="button" class="chip more" onclick={() => (showAll = !showAll)}>
          {showAll ? 'show fewer' : `+${chips.length - MAX_CHIPS} more`}
        </button>
      {/if}
    </div>

    <div class="bar">
      <div class="left">
        <button type="button" class="ghost tweak" aria-expanded={tweaksOpen} aria-controls="tweaks" onclick={() => (tweaksOpen = !tweaksOpen)}>
          <span aria-hidden="true">⚙</span> tweak <span class="dot" class:shown={changed} title="changed from the defaults"></span>
        </button>
        <label class="switch" title="Burn each word onto the picture as it is said">
          <input type="checkbox" bind:checked={captions} /><span class="track"></span> captions
        </label>
        <span class="meter" class:warn={etaSecs > 45}>
          {#if chips.length}
            <b>{chips.length}</b> word{chips.length === 1 ? '' : 's'}{#if spliceCount} · <b>{spliceCount}</b> to splice{/if} · {etaLabel}
          {/if}
        </span>
      </div>
      <div class="right">
        {@render actions?.()}
        <button type="submit" class="go" disabled={busy || !text.trim()}>SAY IT<kbd>Ctrl ↵</kbd></button>
      </div>
    </div>

    <Tweaks bind:opts open={tweaksOpen} {corpusName} />

    <div class="helpers">
      <span><button type="button" onclick={() => void insertAtCaret('~word~')}>~backwards~</button></span>
      <span><button type="button" onclick={() => void insertAtCaret('sooooo')}>loooong</button> holds a letter</span>
      {#if sortedNoises.length > 0}
        <span>
          · noises:
          {#each shownNoises as [k, count] (k)}
            <button type="button" onclick={() => void insertAtCaret(`*${k}*`)}>*{k}* <b>{count}</b></button>{' '}
          {/each}
          {#if sortedNoises.length > shownNoises.length}
            <button type="button" class="linkish" onclick={() => (showAllNoises = true)}>+{sortedNoises.length - shownNoises.length} more</button>
          {/if}
        </span>
      {/if}
    </div>
  </form>

  {#if progress !== null}
    <div class="progress" class:indeterminate={progress < 0}>
      <div class="track"><div class="progress-bar" style:width={progress >= 0 ? `${Math.round(progress * 100)}%` : undefined}></div></div>
    </div>
  {/if}
  <div class="status-row"><div class="status" class:error={statusError} role="status">{status}</div></div>
</section>

{#if sel.length > 0}
  <WordPopover
    bind:text
    {sel}
    anchor={popAnchorEl}
    {corpusName}
    {voices}
    {tuned}
    onSelectSentence={selectSentence}
    onClose={closePopover}
  />
{/if}

<style>
  .composer { padding: 1rem; }
  .input-wrap { position: relative; }
  #text-input {
    display: block; width: 100%;
    background: transparent; border: none; resize: none;
    font-size: clamp(1.15rem, 3.2vw, 1.5rem); line-height: 1.45;
    padding: .5rem .35rem .25rem; min-height: 5.5rem; max-height: 50vh;
    caret-color: var(--yellow);
  }
  #text-input:focus-visible { outline: none; }
  #text-input::placeholder { color: #3e3e45; }

  #text-view {
    font-size: clamp(1.15rem, 3.2vw, 1.5rem); line-height: 1.45;
    padding: .5rem .35rem .25rem; min-height: 5.5rem; max-height: 50vh; overflow-y: auto;
    white-space: pre-wrap; overflow-wrap: anywhere; cursor: text;
  }
  #text-view:focus-visible { outline: 1px dashed var(--line-2); border-radius: 6px; }
  #text-view .fxw { color: var(--yellow); border-bottom: 1px dashed rgba(255, 229, 0, .4); }
  #text-view .fxw.voiced { color: var(--violet); border-bottom-color: rgba(167, 139, 250, .5); }
  #text-view sup { font-size: .5em; margin-left: .1em; opacity: .75; }

  #suggest-box {
    position: absolute; top: calc(100% + 4px); left: 0; right: 0; z-index: 20;
    background: #18181b; border: 1px solid var(--line-2); border-radius: 10px;
    box-shadow: 0 16px 40px rgba(0, 0, 0, .55); max-height: 250px; overflow-y: auto;
    opacity: 0; transform: translateY(-4px); pointer-events: none; transition: opacity .12s, transform .12s var(--ease);
  }
  #suggest-box.open { opacity: 1; transform: none; pointer-events: auto; }
  .suggest-item { display: flex; justify-content: space-between; gap: 1rem; padding: .45rem .8rem; cursor: pointer; font-size: .9rem; }
  .suggest-item:hover, .suggest-item.active { background: #24242a; }
  .suggest-item .s-meta { font-size: .68rem; border-radius: 999px; padding: .1rem .5rem; align-self: center; }
  .suggest-item.phrase .s-meta { color: var(--blue); background: #0b2230; }
  .suggest-item.vocab .s-meta { color: var(--green); background: #0e1f18; }

  .chips { display: flex; flex-wrap: wrap; gap: .3rem; padding: .35rem .35rem .75rem; min-height: 1.9rem; }
  .chip {
    display: inline-flex; align-items: center; gap: .3rem; cursor: pointer;
    font-size: .74rem; line-height: 1; padding: .3rem .5rem; border-radius: 999px;
    border: 1px solid var(--line-2); color: var(--muted); background: var(--raised);
    animation: pop .18s var(--ease); white-space: nowrap;
  }
  .chip:hover { border-color: #4a4a52; }
  .chip.found { color: var(--green); border-color: #1d4d39; background: #0e1f18; }
  .chip.splice { color: var(--amber); border-color: #5a4210; background: #211909; }
  .chip.noise { color: var(--violet); border-color: #463763; background: #1a1526; }
  .chip.missing { color: var(--red); border-color: #5a1f1f; background: #220f0f; }
  .chip.sung { cursor: ns-resize; user-select: none; }
  .chip.sel { outline: 2px solid var(--yellow); outline-offset: 1px; }
  .chip .mark { opacity: .7; font-size: .7rem; }
  .chip .note { color: var(--yellow); font-size: .68rem; }
  .chip .vo { font-size: .6rem; color: var(--violet); margin-left: .15rem; }
  .chip .fx { color: var(--violet); font-size: .66rem; }
  .chip.more { color: var(--dim); border-style: dashed; background: transparent; cursor: pointer; font: inherit; font-size: .74rem; }
  .chip.more:hover { color: var(--text); }
  @keyframes pop { from { transform: scale(.85); opacity: 0; } to { transform: none; opacity: 1; } }

  .bar {
    display: flex; align-items: center; justify-content: space-between; gap: .75rem; flex-wrap: wrap;
    border-top: 1px solid var(--line); padding-top: .75rem;
  }
  .left, .right { display: flex; align-items: center; gap: .5rem; flex-wrap: wrap; }
  .tweak { transition: color .15s, border-color .15s, background .15s; }
  .tweak[aria-expanded='true'] { color: #000; background: var(--yellow); border-color: var(--yellow); }
  .dot { width: 6px; height: 6px; border-radius: 50%; background: var(--amber); display: none; }
  .dot.shown { display: inline-block; }
  .tweak[aria-expanded='true'] .dot { background: #000; }
  .meter { color: var(--dim); font-size: .72rem; padding-left: .25rem; }
  .meter b { color: var(--muted); font-weight: 500; }
  .meter.warn, .meter.warn b { color: var(--amber); }

  .go {
    display: inline-flex; align-items: center; cursor: pointer;
    background: var(--yellow); color: #000; border: none; border-radius: 999px;
    font-family: Impact, 'Arial Black', sans-serif; font-size: 1.1rem; letter-spacing: 1.5px;
    padding: .6rem 1.4rem .55rem;
    box-shadow: 0 6px 20px rgba(255, 229, 0, .18);
    transition: transform .12s var(--ease), background .15s, box-shadow .15s, opacity .15s;
  }
  .go:hover:not(:disabled) { background: var(--yellow-2); box-shadow: 0 8px 26px rgba(255, 229, 0, .28); border-color: transparent; }
  .go:active { transform: scale(.97); }
  .go:disabled { opacity: .35; cursor: not-allowed; box-shadow: none; transform: none; }

  .helpers { display: flex; flex-wrap: wrap; align-items: center; gap: .35rem .6rem; padding: .8rem .35rem 0; color: var(--dim); font-size: .72rem; }
  .helpers button {
    cursor: pointer; background: none; border: 1px solid var(--line); border-radius: 6px;
    padding: .12rem .45rem; font-size: .72rem; color: var(--muted); transition: all .15s;
  }
  .helpers button:hover { color: var(--yellow); border-color: var(--yellow); background: none; }
  .helpers button.linkish { border: none; padding: 0; text-decoration: underline dotted; }
  .helpers button b { color: var(--dim); font-weight: 400; }

  .progress { margin-top: .9rem; }
  .progress .track { height: 3px; background: var(--line); border-radius: 999px; overflow: hidden; }
  .progress-bar { height: 100%; width: 0; background: var(--yellow); border-radius: 999px; transition: width .35s var(--ease); }
  .progress.indeterminate .progress-bar { width: 30%; animation: slide 1.3s ease-in-out infinite; }
  @keyframes slide { from { transform: translateX(-100%); } to { transform: translateX(340%); } }
  .status-row { display: flex; align-items: center; justify-content: space-between; gap: .75rem; margin-top: .4rem; }
  .status { margin-top: .1rem; font-size: .76rem; color: var(--muted); min-height: 1.1em; }
  .status.error { color: var(--red); }

  @media (max-width: 640px) {
    .bar { flex-direction: column-reverse; align-items: stretch; }
    .right { flex-direction: column-reverse; align-items: stretch; }
    .go { justify-content: center; padding: .8rem; }
    .go :global(kbd) { display: none; }
  }
</style>
