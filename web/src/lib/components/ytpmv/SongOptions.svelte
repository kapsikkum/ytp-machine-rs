<script lang="ts" module>
  export interface RenderOptions {
    len: string;
    speed: string;
    transpose: string;
    vary: string;
    balance: boolean;
    accurate: boolean;
    jitter: boolean;
    flip: boolean;
    flash: boolean;
    dim: boolean;
    labels: boolean;
    draft: boolean;
    /** no voice: every part is played by a chip, and no corpus is needed */
    synth: boolean;
  }
</script>

<script lang="ts">
  import { corpora } from '#lib/voice.ts';
  import { VOWELS, type MidiAnalysisExt } from '#lib/ytpmv/model.ts';

  let {
    o = $bindable(),
    analysis,
    onresetparts,
    onapplycorpus,
    onunmuteall,
    onclearsolo,
    onedit
  }: {
    o: RenderOptions;
    analysis?: MidiAnalysisExt;
    onresetparts: () => void;
    onapplycorpus?: (corpus: string) => void;
    onunmuteall?: () => void;
    onclearsolo?: () => void;
    onedit?: (key: string) => void;
  } = $props();

  let bulkCorpus = $state('');

  const transposes = Array.from({ length: 25 }, (_, i) => i - 12);

  const noiseEntries = $derived(Object.entries(analysis?.noises ?? {}));
  const unitKeys = $derived(Object.keys(analysis?.units ?? {}));
  const vowelUnits = $derived(unitKeys.filter((u) => VOWELS.has(u)).slice(0, 8));
  const otherUnits = $derived(unitKeys.filter((u) => !VOWELS.has(u)).slice(0, 8));
  const remainingUnits = $derived(Math.max(0, unitKeys.length - vowelUnits.length - otherUnits.length));
</script>

<div class="panel-song">
  <div id="options">
    <div class="group"><span class="gl">song</span>
      <label>length
        <select bind:value={o.len} onchange={() => onedit?.('opt-len')}>
          <option value="30">first 30s</option>
          <option value="60">first minute</option>
          <option value="0">whole song</option>
        </select>
      </label>
      <label>speed
        <select bind:value={o.speed} onchange={() => onedit?.('opt-speed')}>
          <option value="0.75">slower</option>
          <option value="1">as written</option>
          <option value="1.25">faster</option>
          <option value="1.5">much faster</option>
        </select>
      </label>
      <label title="Move the whole song up or down, in semitones">key
        <select bind:value={o.transpose} onchange={() => onedit?.('opt-transpose')}>
          {#each transposes as t (t)}<option value={String(t)}>{t === 0 ? 'as written' : `${t > 0 ? '+' : ''}${t} semitones`}</option>{/each}
        </select>
      </label>
    </div>

    <div class="group"><span class="gl">sound</span>
      {#if !o.synth}
        <label title="One recording on every beat sounds like a loop. Rotating plays the best few takes of the same word; ultra picks a different word for every hit, each still sung on its note.">variety
          <select bind:value={o.vary} onchange={() => onedit?.('opt-vary')}>
            <option value="off">one take only</option>
            <option value="rotate">rotate takes</option>
            <option value="random">random takes</option>
            <option value="ultra">ultra: different words</option>
          </select>
        </label>
      {/if}
      <label title="Measure how loud each part actually came out and move it to where its job wants it, rather than trusting a fixed table that cannot tell a whisper from a brass patch. Then set the level of the finished mix.">
        <input type="checkbox" bind:checked={o.balance} onchange={() => onedit?.('opt-balance')} /> auto balance
      </label>
      <label title="Only as many notes at once as the chip really had channels for. When a song asks for more, a new note takes a channel over and cuts off what was on it, as the drivers did.">
        <input type="checkbox" bind:checked={o.accurate} onchange={() => onedit?.('opt-accurate')} /> accurate channels
      </label>
      <label title="Leave the voice out: every part is played by the chip, and each tile shows its oscilloscope. Needs no corpus.">
        <input type="checkbox" bind:checked={o.synth} onchange={() => onedit?.('opt-synth')} /> chip only (no voice)
      </label>
      <label title="A hair of level on every hit, and a hair of tuning on drums, so a part sounds played rather than triggered">
        <input type="checkbox" bind:checked={o.jitter} onchange={() => onedit?.('opt-jitter')} /> jitter
      </label>
    </div>

    <div class="group"><span class="gl">picture</span>
      {#if !o.synth}
        <label title="Mirror a tile on every other note, the classic YTPMV look">
          <input type="checkbox" bind:checked={o.flip} onchange={() => onedit?.('opt-flip')} /> flip
        </label>
      {/if}
      <label title="A flash of brightness on every hit">
        <input type="checkbox" bind:checked={o.flash} onchange={() => onedit?.('opt-flash')} /> flash
      </label>
      <label title="Darken a tile when its part is not playing">
        <input type="checkbox" bind:checked={o.dim} onchange={() => onedit?.('opt-dim')} /> dim idle
      </label>
      <label title="Write each part's word on its tile, or what plays it when there is no voice">
        <input type="checkbox" bind:checked={o.labels} onchange={() => onedit?.('opt-labels')} /> labels
      </label>
      <label title="Lower-resolution tiles, so the render is quicker">
        <input type="checkbox" bind:checked={o.draft} onchange={() => onedit?.('opt-draft')} /> draft preview
      </label>
    </div>
  </div>

  <details id="bulk-tools" class="bulk">
    <summary>change multiple parts</summary>
    <div class="tools">
      {#if !o.synth && onapplycorpus}
        <select id="bulk-corpus" bind:value={bulkCorpus} aria-label="Corpus to apply to all voice parts">
          <option value="">Follow song default</option>
          {#each $corpora as c (c.name)}<option value={c.name}>{c.name}</option>{/each}
        </select>
        <button
          id="apply-corpus"
          type="button"
          title="Includes voice parts hidden by the filter"
          onclick={() => onapplycorpus(bulkCorpus)}
        >apply to all voice parts</button>
      {/if}
      {#if onunmuteall}
        <button id="unmute-all" type="button" onclick={onunmuteall}>unmute all</button>
      {/if}
      {#if onclearsolo}
        <button id="clear-solo" type="button" onclick={onclearsolo}>clear solo</button>
      {/if}
      <button type="button" onclick={onresetparts} title="Restore each part's suggested settings; undo can restore your changes">
        reset to suggestions
      </button>
    </div>
  </details>

  {#if o.synth}
    <p class="hint synth-hint">
      No voice: every part is played by the chip and every tile is a picture of its waveform, drawn
      the way that console would draw it. Pick what plays each part with <b>instrument</b>.
    </p>
  {:else if analysis}
    <details class="hint voice-help" id="how">
      <summary>how parts work, and what this voice has besides words</summary>
      <div class="cheat-sheet">
        {#if noiseEntries.length}
          <p>
            Noises that are not words:
            {#each noiseEntries as [k, n], i (k)}
              {#if i > 0}, {/if}<b>*{k}*</b> ({n})
            {/each}.
          </p>
        {/if}
        {#if unitKeys.length}
          <p>
            Single sounds, cut out of words wherever they occur:
            {#each [...vowelUnits, ...otherUnits] as u (u)}
              <code>/{u}/</code>{' '}
            {/each}
            {#if remainingUnits > 0}and {remainingUnits} more. {/if}
            A vowel on its own holds a note better than any word does; the consonants make drums.
          </p>
        {/if}
        <p>
          Type any of them into a part, or pick one from the suggestions.
        </p>
        <p>
          Every part has a suggested word — picked for the <b>kind</b> of sound the part makes (a pop for a
          kick, a hiss for a hi-hat, a long vowel for a tune). Change any of them: type a word or a phrase,
          try another <b>take</b> of the same word, or click an alternative. <b>▶ part</b> plays a few seconds
          of that part on its own. <b>octave</b> moves a part up or down without changing the tune.
          <b>instrument</b> picks what plays a part: <b>auto</b> follows the chip, anything else stays put
          whatever the chip is. A voice part's <b>corpus</b> picks its performer from the installed voices.
          When an OPL or the SNES plays a part, <b>patch</b> picks which instrument.
        </p>
      </div>
    </details>
  {/if}
</div>

<style>
  .panel-song { padding: 1rem; }
  #options { display: flex; flex-direction: column; gap: 1rem; color: var(--muted); font-size: .78rem; }
  .group { display: flex; flex-wrap: wrap; gap: .5rem 1.1rem; align-items: center; }
  .gl { color: var(--dim); font-size: .66rem; letter-spacing: 1.2px; text-transform: uppercase; min-width: 4.2rem; }
  label { display: inline-flex; gap: .4rem; align-items: center; }
  .bulk, .voice-help { margin: 1rem 0 0; padding-top: .65rem; border-top: 1px solid var(--line); font-size: .78rem; }
  .bulk summary, .voice-help summary { cursor: pointer; color: var(--muted); }
  .voice-help summary:hover { color: var(--text); }
  .tools { display: flex; flex-wrap: wrap; gap: .5rem; margin-top: .5rem; align-items: center; }
  .tools button { border-radius: 999px; font-size: .74rem; }
  .tools select { font-size: .74rem; min-height: 32px; }
  .cheat-sheet p, .synth-hint { margin-top: .55rem; color: var(--muted); font-size: .73rem; line-height: 1.6; }
  .cheat-sheet b { color: var(--text); font-weight: 500; }
  .cheat-sheet code { color: var(--yellow); background: var(--raised); padding: .05rem .3rem; border-radius: 3px; font-size: .7rem; }
</style>
