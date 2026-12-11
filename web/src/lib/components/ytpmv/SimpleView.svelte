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

  // The Simple interface: stacked list of parts with everyday controls visible
  // and advanced settings expandable per part.
  let {
    parts,
    analysis,
    defaultVoice,
    chip = '',
    synth = false,
    busy = '',
    sampleErrors = {},
    onplaypart,
    onplayword,
    onvoice,
    onsamplechange,
    ontextinput,
    onedit
  }: {
    parts: Part[];
    analysis: MidiAnalysisExt;
    defaultVoice: string;
    chip?: string;
    synth?: boolean;
    busy?: string;
    sampleErrors?: Record<string, string>;
    onplaypart: (p: Part) => void;
    onplayword: (p: Part) => void;
    onvoice: (p: Part) => void;
    onsamplechange?: (p: Part) => void;
    ontextinput?: (p: Part) => void;
    onedit?: (editKey: string) => void;
  } = $props();

  let expanded = $state<Record<string, boolean>>({});
  let clipsOpen = $state<Record<string, boolean>>({});

  const ins = $derived(analysis.instruments);
  const words = $derived([
    ...Object.keys(analysis.noises ?? {}).map((n) => `*${n}*`),
    ...Object.keys(analysis.units ?? {}).map((u) => `/${u}/`)
  ]);

  function stepTake(p: Part, delta: number) {
    const n = Math.max(1, p.takesCount);
    p.take = ((p.take + delta) % n + n) % n;
    onsamplechange?.(p);
    onedit?.(`${p.id}:take`);
  }

  function stepOctave(p: Part, onChip: boolean, delta: number) {
    const cur = effectiveOctave(p, onChip);
    p.octave = Math.max(-4, Math.min(4, cur + delta));
    p.octaveSet = true;
    onedit?.(`${p.id}:octave`);
  }
</script>

<div class="simple-parts">
  <datalist id="ytpmv-simple-words">{#each words as w (w)}<option value={w}></option>{/each}</datalist>
  {#each parts as p (p.id)}
    {@const pa = analysis.parts.find((x) => x.id === p.id)}
    {@const onChip = isOnChip(analysis, pa, p, chip, synth)}
    {@const tone = effectiveTone(analysis, pa, p, chip, synth)}
    {@const autoT = autoTone(analysis, pa, p, chip, synth)}
    {@const groups = instrumentGroups(analysis, p, chip, synth)}
    {@const badge = pitchBadge(p, p.pitchInfo)}
    {@const showPatch = !p.isDrums && onChip && (['opl2', 'opl3', 'snes'].includes(tone) || (!p.tone && Boolean(pa?.program_table)))}
    <div class="part" class:muted={p.mute} class:solo={p.solo} class:instrumental={onChip}>
      <div class="who">
        <div class="role">{ROLE_ICON[p.role] || '♪'} {ROLE_TEXT[p.role] || p.role}</div>
        <div class="name">{p.instrument || p.name}</div>
        <div class="meta">
          {p.noteCount.toLocaleString()} notes · {partRangeText(p)}{p.polyphony > 1 && !p.isDrums ? ` · up to ${p.polyphony} at once` : ''}
        </div>
        <div class="source-note">
          {onChip ? `plays ${toneLabel(analysis, pa, p, chip, synth)}` : `voice: ${p.corpus || defaultVoice || 'none'}`}
        </div>
        {#if onChip}
          <button type="button" class="play who-play" disabled={busy !== ''} onclick={() => onplaypart(p)}>▶ part</button>
        {/if}
      </div>

      {#if !onChip && !synth}
        <div class="sound">
          <div class="row">
            <input
              type="text"
              list="ytpmv-simple-words"
              maxlength="60"
              value={p.text}
              placeholder="a word or phrase"
              aria-label="Word for {p.instrument}"
              oninput={(e) => {
                p.text = e.currentTarget.value;
                p.take = 0;
                ontextinput?.(p);
                onedit?.(`${p.id}:text`);
              }}
              onchange={(e) => {
                if (e.currentTarget.value !== p.text) {
                  p.text = e.currentTarget.value;
                  p.take = 0;
                  ontextinput?.(p);
                  onedit?.(`${p.id}:text`);
                }
              }}
            />
            <button type="button" class="play" disabled={busy !== '' || !p.text.trim()} onclick={() => onplayword(p)} title="Hear the clip">▶</button>
            <button type="button" aria-label="Previous take" onclick={() => stepTake(p, -1)}>◀</button>
            <span class="take">take {p.take + 1}/{Math.max(1, p.takesCount)}</span>
            <button type="button" aria-label="Next take" onclick={() => stepTake(p, 1)}>▶</button>
          </div>
          <div class="row">
            <button type="button" class="play" disabled={busy !== ''} onclick={() => onplaypart(p)}>▶ part</button>
            <button
              type="button"
              aria-expanded={!!clipsOpen[p.id]}
              onclick={() => (clipsOpen[p.id] = !clipsOpen[p.id])}
            >takes &amp; clip</button>
            {#if badge}
              <span class="badge {badge.cls}" title={badge.title}>{badge.text}</span>
            {/if}
          </div>
          {#if p.alternatives.length}
            <div class="row alts">
              <span class="or">or:</span>
              {#each p.alternatives.slice(0, 6) as a (a.text + ':' + a.take)}
                <button
                  type="button"
                  class="alt"
                  class:on={a.text === p.text && a.take === p.take}
                  onclick={() => {
                    p.text = a.text;
                    p.take = a.take;
                    if (p.text.trim() && p.mute && !p.base.text) {
                      p.mute = false;
                      p.visible = true;
                    }
                    onsamplechange?.(p);
                    onedit?.(`${p.id}:alt`);
                  }}
                >{a.text}{a.take ? ` · ${a.take + 1}` : ''}</button>
              {/each}
            </div>
          {/if}
          {#if sampleErrors[p.id]}<div class="err">{sampleErrors[p.id]}</div>{/if}
          <SampleClipPanel
            part={p}
            {defaultVoice}
            open={!!clipsOpen[p.id]}
            ontakechange={(part) => {
              onsamplechange?.(part);
              onedit?.(`${part.id}:take`);
            }}
          />
        </div>
      {/if}

      <div class="knobs">
        <div class="row">
          {#if !onChip && !synth}
            <select bind:value={p.corpus} aria-label="Voice for {p.instrument}" onchange={() => onvoice(p)}>
              <option value="">voice: {defaultVoice || 'default'}</option>
              {#each $corpora as c (c.name)}<option value={c.name}>{c.name}</option>{/each}
              {#if p.corpus && !$corpora.some((c) => c.name === p.corpus)}
                <option value={p.corpus}>{p.corpus} (not installed)</option>
              {/if}
            </select>
          {/if}
          <select
            value={p.tone}
            aria-label="Instrument for {p.instrument}"
            onchange={(e) => {
              p.tone = e.currentTarget.value;
              const nowOnChip = isOnChip(analysis, pa, p, chip, synth);
              if (nowOnChip && !p.base.text) {
                p.mute = false;
                p.visible = true;
              } else if (!nowOnChip && !synth && p.text.trim()) {
                onsamplechange?.(p);
              }
              onedit?.(`${p.id}:instrument`);
            }}
          >
            <option value="">Auto · {chip || synth ? TONE_TEXT[autoT] || autoT.replace(/-/g, ' ') : 'the voice'}</option>
            {#each groups as g (g.label)}
              <optgroup label={g.label}>
                {#each g.tones as [name, about] (name)}
                  <option value={name} title={about}>{TONE_TEXT[name] || name.replace(/-/g, ' ')}</option>
                {/each}
              </optgroup>
            {/each}
          </select>
        </div>

        <div class="row">
          {#if !p.isDrums}
            <div class="oct">
              <button type="button" disabled={effectiveOctave(p, onChip) <= -4} onclick={() => stepOctave(p, onChip, -1)} aria-label="Octave down">−</button>
              <span>{fmtOct(effectiveOctave(p, onChip))}</span>
              <button type="button" disabled={effectiveOctave(p, onChip) >= 4} onclick={() => stepOctave(p, onChip, 1)} aria-label="Octave up">+</button>
            </div>
          {/if}
          <label class="mix">
            level
            <input
              type="range"
              min="0"
              max="200"
              step="5"
              value={p.volume}
              aria-label="Level of {p.instrument}"
              oninput={(e) => {
                p.volume = Number(e.currentTarget.value);
                onedit?.(`${p.id}:volume`);
              }}
            />
            <span class="tiny">{p.volume}%</span>
          </label>
          <label><input type="checkbox" bind:checked={p.mute} onchange={() => onedit?.(`${p.id}:mute`)} /> mute</label>
          <label><input type="checkbox" bind:checked={p.solo} onchange={() => onedit?.(`${p.id}:solo`)} /> solo</label>
          <button
            type="button"
            aria-expanded={!!expanded[p.id]}
            onclick={() => (expanded[p.id] = !expanded[p.id])}
          >{expanded[p.id] ? 'less' : 'settings'}</button>
        </div>

        {#if expanded[p.id]}
          <div class="adv">
            {#if showPatch}
              <label class="adv-field">
                <span>{['opl2', 'opl3', 'snes'].includes(tone) ? 'patch' : 'MIDI patch'}</span>
                <select
                  value={String(p.program ?? p.base.program ?? 0)}
                  onchange={(e) => {
                    p.program = parseInt(e.currentTarget.value, 10);
                    onedit?.(`${p.id}:program`);
                  }}
                >
                  {#each ins.programs as pname, idx (idx)}
                    <option value={String(idx)}>{idx === p.base.program ? '• ' : ''}{pname}</option>
                  {/each}
                </select>
              </label>
            {/if}

            {#if !onChip && !synth}
              <label class="adv-field">
                <span>sound</span>
                <select
                  value={p.mode}
                  onchange={(e) => {
                    p.mode = e.currentTarget.value as PartMode;
                    onedit?.(`${p.id}:mode`);
                  }}
                >
                  {#each Object.entries(MODE_TEXT) as [v, label] (v)}<option value={v}>{label}</option>{/each}
                </select>
              </label>
            {/if}

            <div class="adv-field">
              <span>pan</span>
              <input
                type="range"
                min="-1"
                max="1"
                step="0.05"
                value={p.pan}
                aria-label="Pan for {p.instrument}"
                oninput={(e) => {
                  p.pan = Number(e.currentTarget.value);
                  onedit?.(`${p.id}:pan`);
                }}
              />
              <span class="tiny">{Math.round(p.pan * 100)}%</span>
              <button type="button" class="mini" onclick={() => { p.pan = 0; onedit?.(`${p.id}:pan`); }}>centre</button>
              <button type="button" class="mini" onclick={() => { p.volume = p.base.volume; onedit?.(`${p.id}:volume`); }}>default vol</button>
            </div>

            <label class="adv-field">
              <span>notes</span>
              <select
                value={p.sustain}
                onchange={(e) => {
                  p.sustain = e.currentTarget.value as PartSustain;
                  onedit?.(`${p.id}:sustain`);
                }}
              >
                <option value="note">stop at note end</option>
                <option value="ring">let it ring</option>
              </select>
            </label>

            <div class="row">
              <label><input type="checkbox" bind:checked={p.visible} onchange={() => onedit?.(`${p.id}:visible`)} /> show tile</label>
              {#if p.isDrums && !onChip && !synth}
                <label>
                  <input
                    type="checkbox"
                    bind:checked={p.hit}
                    onchange={() => {
                      onsamplechange?.(p);
                      onedit?.(`${p.id}:hit`);
                    }}
                  /> drum hit
                </label>
              {/if}
              <button
                type="button"
                class="mini"
                onclick={() => {
                  resetPartToBase(p);
                  onsamplechange?.(p);
                  onedit?.(`${p.id}:reset`);
                }}
              >reset part</button>
            </div>

            <p class="about">{instrumentAbout(analysis, pa, p, chip, synth)}</p>
          </div>
        {/if}
      </div>
    </div>
  {:else}
    <div class="empty">No tracks match this filter.</div>
  {/each}
</div>

<style>
  .simple-parts { display: flex; flex-direction: column; gap: .6rem; padding: 1rem; background: var(--bg); }
  .part {
    display: grid; grid-template-columns: minmax(160px, .9fr) minmax(260px, 1.5fr) minmax(280px, 1.5fr); gap: .75rem 1rem; align-items: start;
    border: 1px solid var(--line); border-radius: 10px; padding: .85rem .95rem; background: var(--surface);
  }
  .part.instrumental { grid-template-columns: minmax(160px, .9fr) minmax(280px, 2fr); }
  .part.muted { opacity: .65; }
  .part.solo { border-color: var(--green); }
  .role { font-size: .66rem; letter-spacing: 1.2px; text-transform: uppercase; color: var(--yellow); }
  .name { color: var(--text); margin: .15rem 0; }
  .meta, .source-note { color: var(--dim); font-size: .72rem; line-height: 1.5; overflow-wrap: anywhere; }
  .who-play { margin-top: .5rem; }
  .row { display: flex; align-items: center; gap: .4rem; flex-wrap: wrap; }
  .row + .row { margin-top: .45rem; }
  .row input[type='text'] { flex: 1; min-width: 7rem; }
  .take { color: var(--muted); font-size: .72rem; min-width: 4.5rem; text-align: center; }
  .play { color: var(--green); }
  .badge { font-size: .68rem; border-radius: 999px; padding: .12rem .45rem; background: var(--raised); color: var(--muted); border: 1px solid var(--line); }
  .badge.good { color: var(--green); border-color: #1d4d39; }
  .badge.meh { color: var(--amber); border-color: #5a4210; }
  .badge.bad { color: var(--red); border-color: #5a1f1f; }
  .or { color: var(--dim); font-size: .68rem; }
  .alt { border-radius: 999px; padding: .1rem .6rem; min-height: 28px; font-size: .7rem; }
  .alt.on { border-color: var(--yellow); color: var(--yellow); }
  .err { color: var(--red); font-size: .72rem; margin-top: .3rem; }
  .knobs select { flex: 1; min-width: 8rem; max-width: 100%; }
  .oct { display: inline-flex; align-items: center; gap: .3rem; }
  .oct button { padding: .12rem .45rem; min-height: 28px; }
  .oct span { min-width: 1.6rem; text-align: center; font-size: .76rem; color: var(--text); }
  .mix { display: inline-flex; align-items: center; gap: .35rem; color: var(--muted); font-size: .72rem; }
  .mix input { max-width: 6rem; }
  .tiny { color: var(--dim); font-size: .68rem; }
  .mini { min-height: 28px; padding: .12rem .45rem; font-size: .68rem; }
  .adv { margin-top: .6rem; padding-top: .55rem; border-top: 1px solid var(--line); display: flex; flex-direction: column; gap: .45rem; }
  .adv-field { display: flex; align-items: center; gap: .45rem; flex-wrap: wrap; font-size: .72rem; color: var(--muted); }
  .adv-field > span:first-child { min-width: 3.5rem; color: var(--dim); }
  .adv-field select { flex: 1; min-width: 9rem; }
  .about { color: var(--muted); font-size: .68rem; line-height: 1.5; margin-top: .2rem; }
  label { color: var(--muted); font-size: .72rem; display: inline-flex; align-items: center; gap: .3rem; }
  .part select, .part input, .part button { font-size: .74rem; }
  .empty { color: var(--muted); font-size: .78rem; padding: 1rem; text-align: center; }
  @media (max-width: 850px) {
    .part, .part.instrumental { grid-template-columns: minmax(0, 1fr); }
  }
</style>
