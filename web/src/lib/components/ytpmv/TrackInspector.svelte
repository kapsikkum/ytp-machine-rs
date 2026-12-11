<script lang="ts">
  import { corpora } from '#lib/voice.ts';
  import {
    autoTone,
    effectiveOctave,
    effectiveTone,
    fmtOct,
    instrumentAbout,
    instrumentGroups,
    isOnChip,
    MODE_TEXT,
    partRangeText,
    pitchBadge,
    resetPartToBase,
    ROLE_ICON,
    ROLE_TEXT,
    TONE_TEXT,
    toneLabel,
    type MidiAnalysisExt,
    type Part,
    type PartMode,
    type PartSustain
  } from '#lib/ytpmv/model.ts';
  import SampleClipPanel from './SampleClipPanel.svelte';

  let {
    part = $bindable(),
    analysis,
    defaultVoice,
    chip = '',
    synth = false,
    busy = '',
    sampleError = '',
    onplaypart,
    onplayword,
    onvoice,
    onsamplechange,
    ontextinput,
    onedit
  }: {
    part: Part | undefined;
    analysis: MidiAnalysisExt;
    defaultVoice: string;
    chip?: string;
    synth?: boolean;
    busy?: string;
    sampleError?: string;
    onplaypart: () => void;
    onplayword: () => void;
    onvoice: () => void;
    onsamplechange?: (p: Part) => void;
    ontextinput?: (p: Part) => void;
    onedit?: (editKey: string) => void;
  } = $props();

  let showClipPanel = $state(false);
  let lastPartId = $state<string | null>(null);

  $effect(() => {
    const id = part?.id ?? null;
    if (id !== lastPartId) {
      lastPartId = id;
      showClipPanel = false;
    }
  });

  const ins = $derived(analysis.instruments);
  const partAnalysis = $derived.by(() => {
    const id = part?.id;
    return id ? analysis.parts.find((p) => p.id === id) : undefined;
  });
  const onChip = $derived(part ? isOnChip(analysis, partAnalysis, part, chip, synth) : false);
  const tone = $derived(part ? effectiveTone(analysis, partAnalysis, part, chip, synth) : 'clean');
  const autoToneName = $derived(part ? autoTone(analysis, partAnalysis, part, chip, synth) : 'clean');
  const groups = $derived(part ? instrumentGroups(analysis, part, chip, synth) : []);
  const badge = $derived(part ? pitchBadge(part, part.pitchInfo) : null);
  const aboutText = $derived(part ? instrumentAbout(analysis, partAnalysis, part, chip, synth) : '');

  const showPatch = $derived(
    Boolean(
      part &&
        !part.isDrums &&
        onChip &&
        (['opl2', 'opl3', 'snes'].includes(tone) || (!part.tone && Boolean(partAnalysis?.program_table)))
    )
  );

  const words = $derived.by(() => {
    const unitList = Object.keys(analysis.units ?? {}).map((u) => `/${u}/`);
    const noiseList = Object.keys(analysis.noises ?? {}).map((n) => `*${n}*`);
    const altList = (part?.alternatives ?? []).map((a) => a.text);
    return [...new Set([...altList, ...noiseList, ...unitList])];
  });

  function stepTake(delta: number) {
    if (!part) return;
    const n = Math.max(1, part.takesCount);
    part.take = ((part.take + delta) % n + n) % n;
    onsamplechange?.(part);
    onedit?.(`${part.id}:take`);
  }

  function stepOctave(delta: number) {
    if (!part) return;
    const cur = effectiveOctave(part, onChip);
    part.octave = Math.max(-4, Math.min(4, cur + delta));
    part.octaveSet = true;
    onedit?.(`${part.id}:octave`);
  }

  function setTextValue(value: string) {
    if (!part) return;
    part.text = value;
    part.take = 0;
    ontextinput?.(part);
    onedit?.(`${part.id}:text`);
  }

  function pickAlt(text: string, take: number) {
    if (!part) return;
    part.text = text;
    part.take = take;
    if (part.text.trim() && part.mute && !part.base.text) {
      part.mute = false;
      part.visible = true;
    }
    onsamplechange?.(part);
    onedit?.(`${part.id}:alt`);
  }

  function setProgramValue(raw: string) {
    if (!part) return;
    part.program = parseInt(raw, 10);
    onedit?.(`${part.id}:program`);
  }

  function setModeValue(raw: string) {
    if (!part) return;
    part.mode = raw as PartMode;
    onedit?.(`${part.id}:mode`);
  }

  function setSustainValue(raw: string) {
    if (!part) return;
    part.sustain = raw as PartSustain;
    onedit?.(`${part.id}:sustain`);
  }

  function setVolumePercent(raw: number) {
    if (!part || !Number.isFinite(raw)) return;
    part.volume = Math.max(0, Math.min(200, Math.round(raw)));
    onedit?.(`${part.id}:volume`);
  }

  function setPanValue(raw: number) {
    if (!part || !Number.isFinite(raw)) return;
    part.pan = Math.max(-1, Math.min(1, raw));
    onedit?.(`${part.id}:pan`);
  }

  function setFlag(key: 'mute' | 'solo' | 'visible' | 'hit', checked: boolean) {
    if (!part) return;
    part[key] = checked;
    if (key === 'hit') onsamplechange?.(part);
    onedit?.(`${part.id}:${key}`);
  }

  function onInstrumentChange(value: string) {
    if (!part) return;
    part.tone = value;
    const nowOnChip = isOnChip(analysis, partAnalysis, part, chip, synth);
    if (nowOnChip && !part.base.text) {
      part.mute = false;
      part.visible = true;
    } else if (!nowOnChip && !synth && part.text.trim()) {
      onsamplechange?.(part);
    }
    onedit?.(`${part.id}:instrument`);
  }

  function onResetPart() {
    if (!part) return;
    resetPartToBase(part);
    onsamplechange?.(part);
    onedit?.(`${part.id}:reset`);
  }
</script>

{#if part}
  {@const p = part}
  <div class="part" class:instrumental={onChip} class:muted={p.mute} class:solo={p.solo}>
    <div class="who">
      <div class="role">{ROLE_ICON[p.role] || '♪'} {ROLE_TEXT[p.role] || p.role}</div>
      <div class="name">{p.instrument || p.name}</div>
      <div class="meta">
        {p.noteCount.toLocaleString()} notes · {partRangeText(p)}{p.polyphony > 1 && !p.isDrums ? ` · up to ${p.polyphony} at once` : ''}
      </div>
      <div class="source-note">
        {#if onChip}
          plays {toneLabel(analysis, partAnalysis, p, chip, synth)}
        {:else}
          voice: {p.corpus || defaultVoice || 'none'}{p.corpus ? ' · track override' : ' · song default'}
        {/if}
      </div>
      <button type="button" class="play" disabled={busy !== ''} onclick={onplaypart} title="Hear a few seconds of this part on its own">
        {busy === 'part' ? '… mixing' : '▶ part'}
      </button>
    </div>

    {#if !onChip && !synth}
      <div class="sound">
        <div class="row">
          <input
            type="text"
            list="ytpmv-words"
            maxlength="60"
            value={p.text}
            placeholder="a word or phrase"
            aria-label="Sample for {p.instrument}"
            oninput={(e) => setTextValue(e.currentTarget.value)}
            onchange={(e) => {
              if (e.currentTarget.value !== p.text) setTextValue(e.currentTarget.value);
            }}
          />
          <datalist id="ytpmv-words">{#each words as w (w)}<option value={w}></option>{/each}</datalist>
        </div>
        <div class="row">
          <button type="button" class="play" disabled={busy !== '' || !p.text.trim()} onclick={onplayword} title="Hear the clip for this word">
            {busy === 'word' ? '…' : '▶'}
          </button>
          <button type="button" aria-label="Previous take" onclick={() => stepTake(-1)}>◀</button>
          <span class="take">take {p.take + 1}/{Math.max(1, p.takesCount)}</span>
          <button type="button" aria-label="Next take" onclick={() => stepTake(1)}>▶</button>
          <button
            type="button"
            aria-expanded={showClipPanel}
            title="Browse numbered takes and watch the sample here"
            onclick={() => (showClipPanel = !showClipPanel)}
          >takes &amp; clip</button>
          {#if badge}
            <span class="badge {badge.cls}" title={badge.title}>{badge.text}</span>
          {/if}
        </div>
        <div class="alts">
          {#if p.alternatives.length}
            <span class="or">or:</span>
            {#each p.alternatives as a (a.text + ':' + a.take)}
              <button
                type="button"
                class="alt"
                class:on={a.text === p.text && a.take === p.take}
                title="score {a.score.toFixed(2)}"
                onclick={() => pickAlt(a.text, a.take)}
              >{a.text}{a.take ? ` · ${a.take + 1}` : ''}</button>
            {/each}
          {:else}
            <span class="or">{analysis.corpus ? 'no other words suit this part' : 'install a voice to get word suggestions'}</span>
          {/if}
        </div>
        {#if sampleError}<div class="err">{sampleError}</div>{/if}
        <SampleClipPanel
          part={p}
          {defaultVoice}
          open={showClipPanel}
          ontakechange={(next) => {
            onsamplechange?.(next);
            onedit?.(`${next.id}:take`);
          }}
        />
      </div>
    {/if}

    <div class="knobs">
      <div class="kv">
        <div class="kvrow" title="What plays this part. Auto follows the global chip; anything else stays put.">
          <span class="k">instrument</span>
          <span class="v">
            <select
              value={p.tone}
              aria-label="Instrument for {p.instrument}"
              onchange={(e) => onInstrumentChange(e.currentTarget.value)}
            >
              <option value="">
                Auto · {chip || synth ? TONE_TEXT[autoToneName] || autoToneName.replace(/-/g, ' ') : 'the voice'}
              </option>
              {#each groups as g (g.label)}
                <optgroup label={g.label}>
                  {#each g.tones as [name, about] (name)}
                    <option value={name} title={about}>{TONE_TEXT[name] || name.replace(/-/g, ' ')}</option>
                  {/each}
                </optgroup>
              {/each}
            </select>
          </span>
        </div>

        {#if !onChip && !synth}
          <div class="kvrow" title="Choose the voice for this track. Song default follows the default voice above the timeline.">
            <span class="k">voice</span>
            <span class="v">
              <select
                value={p.corpus}
                onchange={(e) => {
                  if (part) {
                    part.corpus = e.currentTarget.value;
                    onvoice();
                  }
                }}
                aria-label="Voice for {p.instrument}"
              >
                <option value="">song default{defaultVoice ? ` (${defaultVoice})` : ''}</option>
                {#each $corpora as c (c.name)}<option value={c.name}>{c.name}</option>{/each}
                {#if p.corpus && !$corpora.some((c) => c.name === p.corpus)}
                  <option value={p.corpus}>{p.corpus} (not installed)</option>
                {/if}
              </select>
            </span>
          </div>
        {/if}

        {#if showPatch}
          <div class="kvrow" title="Choose a GM patch for OPL / SNES, or the MIDI instrument used to pick the automatic chip sound.">
            <span class="k">{['opl2', 'opl3', 'snes'].includes(tone) ? 'patch' : 'MIDI patch'}</span>
            <span class="v">
              <select
                value={String(p.program ?? p.base.program ?? 0)}
                aria-label="Patch for {p.instrument}"
                onchange={(e) => setProgramValue(e.currentTarget.value)}
              >
                {#each ins.programs as pname, idx (idx)}
                  <option value={String(idx)}>{idx === p.base.program ? '• ' : ''}{pname}</option>
                {/each}
              </select>
            </span>
          </div>
        {/if}

        {#if !p.isDrums}
          <div class="kvrow" title="Move the part up or down without changing the tune">
            <span class="k">octave</span>
            <span class="v oct">
              <button type="button" disabled={effectiveOctave(p, onChip) <= -4} onclick={() => stepOctave(-1)} aria-label="Octave down">−</button>
              <span>{fmtOct(effectiveOctave(p, onChip))}</span>
              <button type="button" disabled={effectiveOctave(p, onChip) >= 4} onclick={() => stepOctave(1)} aria-label="Octave up">+</button>
            </span>
          </div>
        {/if}

        {#if !onChip && !synth}
          <div class="kvrow" title="How the clip is put on the note">
            <span class="k">sound</span>
            <span class="v">
              <select
                value={p.mode}
                aria-label="Pitch mode for {p.instrument}"
                onchange={(e) => setModeValue(e.currentTarget.value)}
              >
                {#each Object.entries(MODE_TEXT) as [v, label] (v)}
                  <option value={v}>{label}</option>
                {/each}
              </select>
            </span>
          </div>
        {/if}

        <div class="kvrow">
          <span class="k">level</span>
          <span class="v mix">
            <input
              type="range"
              min="0"
              max="200"
              step="5"
              value={p.volume}
              aria-label="Volume for {p.instrument}"
              oninput={(e) => setVolumePercent(Number(e.currentTarget.value))}
            />
            <input
              type="number"
              min="0"
              max="200"
              step="5"
              value={p.volume}
              aria-label="Volume percent for {p.instrument}"
              oninput={(e) => e.currentTarget.value !== '' && setVolumePercent(Number(e.currentTarget.value))}
            />
            <span class="tiny">%</span>
            <button
              type="button"
              class="mini"
              title="Restore the suggested volume"
              onclick={() => setVolumePercent(p.base.volume)}
            >default</button>
          </span>
        </div>

        <div class="kvrow">
          <span class="k">pan</span>
          <span class="v mix">
            <input
              type="range"
              min="-1"
              max="1"
              step="0.05"
              value={p.pan}
              aria-label="Pan for {p.instrument}"
              oninput={(e) => setPanValue(Number(e.currentTarget.value))}
            />
            <input
              type="number"
              min="-100"
              max="100"
              step="5"
              value={Math.round(p.pan * 100)}
              aria-label="Pan percent for {p.instrument}"
              title="−100 left, 0 centre, +100 right"
              oninput={(e) => e.currentTarget.value !== '' && setPanValue(Number(e.currentTarget.value) / 100)}
            />
            <span class="tiny">%</span>
            <button
              type="button"
              class="mini"
              onclick={() => setPanValue(0)}
            >centre</button>
          </span>
        </div>

        <div class="kvrow" title="Cut each sound at the end of its note, or let it ring until the next one">
          <span class="k">notes</span>
          <span class="v">
            <select
              value={p.sustain}
              aria-label="Note length for {p.instrument}"
              onchange={(e) => setSustainValue(e.currentTarget.value)}
            >
              <option value="note">stop at note end</option>
              <option value="ring">let it ring</option>
            </select>
          </span>
        </div>
      </div>

      <div class="flags">
        <label><input type="checkbox" checked={p.mute} onchange={(e) => setFlag('mute', e.currentTarget.checked)} /> mute</label>
        <label title="Audition this part in the mix preview without changing mute or the final render">
          <input type="checkbox" checked={p.solo} onchange={(e) => setFlag('solo', e.currentTarget.checked)} /> solo
        </label>
        <label><input type="checkbox" checked={p.visible} onchange={(e) => setFlag('visible', e.currentTarget.checked)} /> show tile</label>
        {#if p.isDrums && !onChip && !synth}
          <label title="Cut the word down to a drum sound (the pop of a b, the hiss of an s) instead of saying the whole word">
            <input
              type="checkbox"
              checked={p.hit}
              onchange={(e) => setFlag('hit', e.currentTarget.checked)}
            /> drum hit
          </label>
        {/if}
        <button type="button" class="mini" onclick={onResetPart}>reset part</button>
      </div>

      <p class="instrument-description">{aboutText}</p>
    </div>
  </div>
{:else}
  <div class="none">Select a track to edit its voice or chip instrument.</div>
{/if}

<style>
  .none { padding: 1.5rem; font-size: .8rem; color: var(--muted); }
  .part {
    display: grid; grid-template-columns: minmax(240px, 1fr) minmax(300px, 1.15fr); gap: 1rem 1.5rem; align-items: start;
    background: var(--surface); padding: 1rem;
  }
  .part.muted { opacity: .82; }
  .part.solo .who { border-bottom-color: var(--green); }
  .part.instrumental .knobs { grid-column: 1 / -1; max-width: 820px; }
  .who { grid-column: 1 / -1; display: flex; align-items: baseline; gap: .4rem .8rem; flex-wrap: wrap; padding-bottom: .7rem; border-bottom: 1px solid var(--line); }
  .who .role { font-size: .66rem; letter-spacing: 1.2px; text-transform: uppercase; color: var(--yellow); }
  .who .name { color: var(--text); font-size: .85rem; }
  .who .meta { color: var(--dim); font-size: .67rem; line-height: 1.5; }
  .who .source-note { color: var(--muted); font-size: .67rem; }
  .who .play { margin-left: auto; }
  button.play { color: var(--green); }
  .sound .row { display: flex; align-items: center; gap: .35rem; flex-wrap: wrap; }
  .sound .row + .row { margin-top: .45rem; }
  .sound input[type='text'] { flex: 1 0 100%; min-width: 7rem; }
  .take { color: var(--muted); font-size: .74rem; min-width: 5.5rem; text-align: center; }
  .badge { font-size: .7rem; border-radius: 999px; padding: .15rem .5rem; background: var(--raised); color: var(--muted); border: 1px solid var(--line); }
  .badge.good { color: var(--green); border-color: #1d4d39; }
  .badge.meh { color: var(--amber); border-color: #5a4210; }
  .badge.bad { color: var(--red); border-color: #5a1f1f; }
  .alts { margin-top: .5rem; display: flex; flex-wrap: wrap; gap: .3rem; max-height: 100px; overflow: auto; }
  .alt { border-radius: 999px; padding: .1rem .6rem; min-height: 28px; }
  .alt.on { border-color: var(--yellow); color: var(--yellow); }
  .or { color: var(--dim); font-size: .7rem; }
  .err { color: var(--red); font-size: .72rem; margin-top: .35rem; }
  .part select, .part input, .part button { font-size: .72rem; border-radius: 4px; min-height: 34px; }
  .part .alt { border-radius: 999px; min-height: 28px; }
  .part .mini { min-height: 28px; padding: .15rem .45rem; font-size: .68rem; }
  .knobs .kv { display: grid; grid-template-columns: 68px minmax(0, 1fr); gap: .4rem .6rem; align-items: center; }
  .knobs .kvrow { display: contents; }
  .knobs .k { color: var(--dim); font-size: .7rem; text-align: right; white-space: nowrap; }
  .knobs .v { display: flex; align-items: center; gap: .4rem; min-width: 0; }
  .knobs .v select { width: 100%; white-space: normal; }
  .oct button { padding: .12rem .5rem; }
  .oct span { min-width: 1.8rem; text-align: center; color: var(--text); font-size: .8rem; }
  .mix { flex-wrap: wrap; }
  .mix input[type='range'] { flex: 1; min-width: 3rem; max-width: 7rem; }
  .mix input[type='number'] { width: 4.2rem; font-size: .76rem; }
  .tiny { color: var(--dim); font-size: .68rem; }
  .flags { display: flex; flex-wrap: wrap; gap: .4rem .8rem; margin-top: .6rem; padding-top: .55rem; border-top: 1px solid var(--line); align-items: center; }
  .flags label { color: var(--muted); font-size: .72rem; display: inline-flex; align-items: center; gap: .3rem; }
  .instrument-description { margin: .65rem 0 0; color: var(--muted); font-size: .68rem; line-height: 1.6; }
  @media (max-width: 650px) {
    .part { grid-template-columns: minmax(0, 1fr); gap: 1rem; padding: .8rem; }
  }
</style>
