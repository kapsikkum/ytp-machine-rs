<script lang="ts">
  import { corpora } from '#lib/voice.ts';
  import { CHIP_FLAVOURS, CHIPS, CONSOLE_NAMES, soundsVoice, splitChipFlavour } from '#lib/ytpmv/model.ts';

  let {
    voice = $bindable(''),
    chip = $bindable(''),
    synth = $bindable(false),
    chipsInfo = {},
    onchipchange
  }: {
    voice?: string;
    chip?: string;
    synth?: boolean;
    chipsInfo?: Record<string, string>;
    onchipchange?: () => void;
  } = $props();

  const synthChips = CHIPS.filter((c) => c && !soundsVoice(c));
  const voiceChips = CHIPS.filter((c) => c && soundsVoice(c));

  const chipAbout = $derived(
    chip && chipsInfo[chip]
      ? chipsInfo[chip]
      : 'No emulation: Auto tracks use recorded voices. Individually chosen chip instruments still play.'
  );

  function chipLabel(c: string): string {
    const isV = soundsVoice(c);
    const key = c.replace(/-voice$/, '');
    const name = CONSOLE_NAMES[key] || key;
    return `${name} · ${isV ? 'sampled voice' : 'instruments'}`;
  }

  const CHIP_ONLY = '__chip__';
  const voiceSelectValue = $derived(synth ? CHIP_ONLY : voice);

  const flavourSplit = $derived(splitChipFlavour(chip));
  const flavourOptions = $derived(CHIP_FLAVOURS[flavourSplit.machine] ?? []);
  const showFlavour = $derived(flavourOptions.length > 0 && !soundsVoice(chip));

  function onChipSelect(val: string) {
    // Re-picking the same machine keeps its flavour; a new machine resets it.
    if (val !== flavourSplit.machine) chip = val;
    onchipchange?.();
  }

  function onFlavourSelect(val: string) {
    chip = val ? `${flavourSplit.machine}-${val}` : flavourSplit.machine;
    onchipchange?.();
  }

  function onVoiceSelect(val: string) {
    if (val === CHIP_ONLY) {
      synth = true;
      if (!chip) chip = 'md';
      else if (soundsVoice(chip)) chip = chip.replace(/-voice$/, '');
    } else {
      synth = false;
      voice = val;
    }
    onchipchange?.();
  }
</script>

<section class="card wbcard" aria-label="Song sound defaults">
  <div class="title"><b>Song sound</b><small>Used unless a track overrides</small></div>

  <label title="The voice inherited by tracks using the song default. Choose Chip instruments only to use synthesizers on every track.">
    Default voice
    <select
      value={voiceSelectValue}
      aria-label="Default voice"
      onchange={(e) => onVoiceSelect((e.currentTarget as HTMLSelectElement).value)}
    >
      {#each $corpora as c (c.name)}<option value={c.name}>{c.name}</option>{/each}
      <option value={CHIP_ONLY}>Chip instruments only</option>
    </select>
  </label>

  <label title="Choose the console for the whole song. Auto tracks follow this choice; individual instrument overrides stay as chosen.">
    Global chip
    <select value={flavourSplit.machine} aria-label="Global chip" onchange={(e) => onChipSelect((e.currentTarget as HTMLSelectElement).value)}>
      <option value="">No emulation</option>
      <optgroup label="Chip instruments">
        {#each synthChips as c (c)}
          <option value={c}>{chipLabel(c)}</option>
        {/each}
      </optgroup>
      <optgroup label="Sampled voice through a chip">
        {#each voiceChips as c (c)}
          <option value={c} disabled={synth}>{chipLabel(c)}</option>
        {/each}
      </optgroup>
    </select>
  </label>

  {#if showFlavour}
    <label title="Named instrument bank for this chip: every auto track uses the bank's instruments and drums.">
      Flavour
      <select value={flavourSplit.flavour} aria-label="Chip flavour" onchange={(e) => onFlavourSelect((e.currentTarget as HTMLSelectElement).value)}>
        <option value="">Default</option>
        {#each flavourOptions as f (f.value)}
          <option value={f.value}>{f.label}</option>
        {/each}
      </select>
    </label>
  {/if}

  <span id="chip-about" class="chip-about">{chipAbout}</span>

  <details class="help">
    <summary>About defaults</summary>
    <p>
      Tracks set to Auto follow the global chip. Choose an instrument in the selected track to override it.
      Voice menus let each track follow the default voice or use another installed voice.
    </p>
  </details>
</section>

<style>
  .wbcard {
    width: 100%; margin: 0; border-radius: 0; padding: .65rem 1rem; background: var(--surface);
    display: flex; flex-wrap: wrap; align-items: center; gap: .6rem 1.2rem;
  }
  .title { display: flex; flex-direction: column; gap: .2rem; margin-right: 1rem; }
  .title b { font-size: .78rem; font-weight: 500; }
  .title small { font-size: .62rem; color: var(--muted); }
  label { display: flex; flex-direction: column; align-items: flex-start; gap: .3rem; color: var(--muted); font-size: .65rem; }
  select { width: 240px; max-width: 100%; min-width: 0; min-height: 33px; font-size: .74rem; }
  .chip-about { flex: 1 1 220px; color: var(--dim); font-size: .7rem; line-height: 1.5; }
  .help { font-size: .65rem; color: var(--muted); max-width: 100%; margin-left: auto; }
  .help summary { cursor: pointer; padding: .5rem 0; }
  .help[open] { flex-basis: 100%; }
  .help p { margin: .3rem 0; max-width: 90ch; line-height: 1.6; }
  @media (max-width: 650px) {
    .title { flex-basis: 100%; flex-direction: row; align-items: baseline; gap: .6rem; }
    label { flex: 1 1 180px; min-width: 0; }
    select { width: 100%; }
  }
</style>
