<script lang="ts">
  import { goto } from '$app/navigation';
  import { api, ApiError, errorText, NotImplementedError, type AdminSettings, type QueueStatus } from '#lib/api.ts';
  import type { JobRecord, JobState } from '#lib/types.ts';
  import { can } from '#lib/auth.ts';
  import { persisted, storage } from '#lib/store.ts';
  import { corpora, loadCorpora, selectedVoice } from '#lib/voice.ts';
  import { jobEvents, subscribeTopic } from '#lib/ws.ts';
  import { serializeYtpOptions, withDefaults, type Options } from '#lib/ytp/options.ts';
  import TopBar from '#lib/components/TopBar.svelte';
  import Composer from '#lib/components/ytp/Composer.svelte';
  import History, { type PastEntry } from '#lib/components/ytp/History.svelte';
  import ResultCard, { type ResultWord } from '#lib/components/ytp/ResultCard.svelte';

  let text = $state(storage.get('ytp-draft', ''));
  let opts = $state<Options>(withDefaults(storage.get<Options>('ytp-opts', {})));
  let captions = $state(storage.get('ytp-captions', true));
  let tweaksOpen = $state(storage.get('ytp-tweaks-open', false));
  const history = persisted<PastEntry[]>('ytp-history', []);

  $effect(() => storage.set('ytp-draft', text));
  $effect(() => storage.set('ytp-opts', opts));
  $effect(() => storage.set('ytp-captions', captions));
  $effect(() => storage.set('ytp-tweaks-open', tweaksOpen));

  let busy = $state(false);
  let status = $state('');
  let statusError = $state(false);
  let jobId = $state<string | null>(null);
  let job = $state<JobRecord | null>(null);
  let currentResult = $state<PastEntry | null>(null);
  let lastText = $state('');
  let resultWrap = $state<HTMLDivElement>();

  // Vocab & noises for the active corpus
  const activeCorpus = $derived($corpora.find((x) => x.name === $selectedVoice) ?? $corpora[0]);
  const corpusName = $derived(activeCorpus?.name ?? '');
  const voiceNames = $derived($corpora.map((c) => c.name));

  let vocab = $state<Record<string, number> | null>(null);
  let noises = $state<Record<string, number>>({});
  let lexSeq = 0;

  async function loadLexicon(name: string) {
    const seq = ++lexSeq;
    if (!name) {
      vocab = null;
      noises = {};
      return;
    }
    try {
      const [wRes, nRes] = await Promise.all([
        api.corpora.words(name).catch(() => null),
        api.corpora.noises(name).catch(() => null)
      ]);
      if (seq !== lexSeq || name !== corpusName) return;
      vocab = wRes?.words ?? null;
      noises = nRes?.noises ?? {};
    } catch {
      if (seq === lexSeq) {
        vocab = null;
        noises = {};
      }
    }
  }

  $effect(() => {
    void loadLexicon(corpusName);
  });

  const progress = $derived.by<number | null>(() => {
    if (!busy) return null;
    const ev = jobId ? $jobEvents[jobId] : undefined;
    return ev ? ev.progress : -1;
  });

  const terminal = (s: JobState) => s === 'done' || s === 'failed' || s === 'cancelled';

  async function refresh(id: string) {
    try {
      const j = await api.jobs.get(id);
      if (id !== jobId) return;
      job = j;
      if (!terminal(j.state)) return;
      busy = false;
      statusError = j.state === 'failed';
      if (j.state === 'done' && j.result_url) {
        status = 'done';
        const entry: PastEntry = {
          jobId: j.id,
          text: j.text,
          url: j.result_url,
          tokens: j.report?.tokens ?? [],
          timeline: j.timeline ?? [],
          corpus: j.voice,
          seed: typeof j.options?.seed === 'string' ? j.options.seed : '',
          warnings: j.warnings ?? [],
          duration: j.duration,
          size_bytes: j.size_bytes,
          at: Date.now()
        };
        currentResult = entry;
        history.update((h) =>
          [entry, ...h.filter((x) => (x.url ? x.url !== entry.url : x.text !== entry.text))].slice(0, 100)
        );
        void loadCorpora();
      } else {
        status = j.state === 'failed' ? (j.error ?? 'failed') : j.state === 'cancelled' ? 'cancelled' : 'done';
      }
    } catch (e) {
      if (id !== jobId) return;
      if (e instanceof ApiError && (e.status === 404 || e.status === 401 || e.status === 403)) {
        busy = false;
        statusError = true;
        status = errorText(e);
      }
    }
  }

  $effect(() => {
    const id = jobId;
    const ev = id ? $jobEvents[id] : undefined;
    if (!id || !ev) return;
    if (!terminal(ev.state)) {
      status = ev.message ?? ev.state;
    } else if (job?.state !== ev.state) {
      void refresh(id);
    }
  });

  $effect(() => {
    const id = jobId;
    if (!id || !busy) return;
    const t = setInterval(() => void refresh(id), 2500);
    return () => clearInterval(t);
  });

  const words = $derived.by<ResultWord[]>(() => {
    const toks = currentResult?.tokens;
    if (!toks) return [];
    const at = new Map((currentResult?.timeline ?? []).map((s) => [s.i, s]));
    return toks.map((t, i) => ({
      word: t.stretched ?? t.shown ?? t.word,
      rawWord: t.word,
      kind: t.status,
      start: at.get(i)?.start,
      end: at.get(i)?.end,
      clips: t.clips,
      approx: t.approx,
      voice: t.voice
    }));
  });

  const summary = $derived.by(() => {
    if (!currentResult) return '';
    const toks = currentResult.tokens ?? [];
    const parts: string[] = [];
    if (currentResult.duration !== undefined) parts.push(`${currentResult.duration.toFixed(1)} s`);
    const n = (s: string) => toks.filter((t) => t.status === s).length;
    if (n('run')) parts.push(`${n('run')} in real phrases`);
    if (n('found')) parts.push(`${n('found')} clips`);
    if (n('spliced')) parts.push(`${n('spliced')} spliced`);
    if (n('missing')) parts.push(`${n('missing')} missing`);
    if (currentResult.size_bytes !== undefined) parts.push(`${(currentResult.size_bytes / 1048576).toFixed(1)} MB`);
    return parts.join(' · ');
  });

  async function generate(customText?: string, seedOverride = '') {
    const said = (customText ?? text).trim();
    if (!said || busy) return;
    busy = true;
    lastText = said;
    statusError = false;
    status = 'asking the server…';
    jobId = null;
    job = null;
    try {
      const r = await api.ytp.generate({
        text: said,
        voice: corpusName || undefined,
        captions,
        options: serializeYtpOptions(opts, seedOverride)
      });
      jobId = r.job_id;
      subscribeTopic(`job:${r.job_id}`);
      status = 'queued';
      void refresh(r.job_id);
    } catch (e) {
      busy = false;
      status = errorText(e);
      statusError = !(e instanceof NotImplementedError);
    }
  }

  async function cancel() {
    const id = jobId;
    if (!id) return;
    status = 'cancelling…';
    try {
      await api.jobs.cancel(id);
    } catch (e) {
      statusError = true;
      status = errorText(e);
      return;
    }
    void refresh(id);
  }

  function again() {
    if (busy) return;
    const said = currentResult?.text ?? (lastText || text);
    if (!said.trim()) return;
    void generate(said, '');
  }

  function same() {
    if (busy || !currentResult?.seed) return;
    void generate(currentResult.text, currentResult.seed);
  }

  function playPast(entry: PastEntry) {
    if (!entry.url) {
      text = entry.text;
      return;
    }
    lastText = entry.text;
    currentResult = entry;
    statusError = false;
    status = '';
    setTimeout(() => resultWrap?.scrollIntoView({ behavior: 'smooth', block: 'nearest' }), 20);
  }

  function useHistoryText(t: string) {
    text = t;
    statusError = false;
    status = 'That text is back in the box: change it, or say it again.';
    window.scrollTo({ top: 0, behavior: 'smooth' });
  }

  function dropMissingFromHistory(url: string) {
    history.update((h) => h.filter((x) => x.url !== url));
    if (currentResult?.url === url) currentResult = null;
  }

  let opening = $state(false);
  async function openInStudio() {
    const j = job;
    const targetText = j?.text ?? currentResult?.text ?? text;
    const targetVoice = j?.voice ?? currentResult?.corpus ?? corpusName;
    const targetOpts = j?.options ?? serializeYtpOptions(opts, currentResult?.seed ?? '');
    if ((!j && !currentResult) || !$can('project.write')) {
      const q = new URLSearchParams({ mode: 'ytp', prompt: targetText });
      void goto('/studio?' + q.toString());
      return;
    }
    opening = true;
    try {
      const r = await api.ytp.plan({
        text: targetText,
        voice: targetVoice,
        captions: j?.captions ?? captions,
        options: targetOpts,
        save: true
      });
      await goto(`/studio?project=${r.id}`);
    } catch (e) {
      statusError = true;
      status = errorText(e);
    } finally {
      opening = false;
    }
  }

  const stats = $derived.by(() => {
    return activeCorpus ? { words: activeCorpus.words, clips: activeCorpus.clips, sources: activeCorpus.sources } : null;
  });

  // ── Server Settings Modal ──────────────────────────────────────────────────
  let settingsOpen = $state(false);
  let settingsLoading = $state(false);
  let settingsSaving = $state(false);
  let settingsError = $state('');
  let settingsStatus = $state('');
  let adminCfg = $state<AdminSettings | null>(null);
  let queueCfg = $state<QueueStatus | null>(null);
  let cfgEncoder = $state('libx264');
  let cfgWorkers = $state(1);
  let cfgCacheMb = $state(500);
  let encoderChoices = $state<{ name: string; available: boolean }[]>([{ name: 'libx264', available: true }]);

  function encoderLabel(name: string): string {
    if (name === 'libx264') return 'libx264 (CPU ultrafast)';
    if (name === 'h264_nvenc') return 'NVENC (NVIDIA GPU)';
    if (name === 'h264_qsv') return 'QuickSync (Intel GPU)';
    return name;
  }

  async function openServerSettings() {
    settingsOpen = true;
    settingsLoading = true;
    settingsError = '';
    settingsStatus = '';
    try {
      const [s, q, enc] = await Promise.all([
        api.adminSettings(),
        api.queueStatus().catch(() => null),
        api.admin.encoders().catch(() => null)
      ]);
      adminCfg = s;
      queueCfg = q;
      cfgEncoder = s.encoder ?? 'libx264';
      cfgWorkers = s.encode_workers ?? s.workers ?? 1;
      cfgCacheMb = s.clip_cache_max_mb ?? s.clip_cache_mb ?? 500;
      if (s.available_encoders && !Array.isArray(s.available_encoders)) {
        encoderChoices = Object.entries(s.available_encoders).map(([name, available]) => ({ name, available }));
      } else if (enc?.encoders?.length) {
        encoderChoices = enc.encoders.map((e) => ({ name: e.encoder, available: e.available }));
      } else if (Array.isArray(s.available_encoders)) {
        encoderChoices = s.available_encoders.map((name) => ({ name, available: true }));
      } else {
        encoderChoices = [{ name: cfgEncoder, available: true }];
      }
    } catch (e) {
      settingsError = errorText(e);
    } finally {
      settingsLoading = false;
    }
  }

  async function saveServerSettings() {
    settingsSaving = true;
    settingsError = '';
    settingsStatus = '';
    try {
      const updated = await api.updateAdminSettings({
        encoder: cfgEncoder,
        encode_workers: Math.max(1, Math.min(8, Math.round(Number(cfgWorkers) || 1))),
        clip_cache_mb: Math.max(0, Math.round(Number(cfgCacheMb) || 0))
      });
      adminCfg = updated;
      settingsOpen = false;
    } catch (e) {
      settingsError = errorText(e);
    } finally {
      settingsSaving = false;
    }
  }

  async function reloadServerCaches() {
    settingsStatus = 'reloading…';
    settingsError = '';
    try {
      await api.reloadCaches();
      settingsStatus = 'caches reloaded';
      void loadLexicon(corpusName);
    } catch (e) {
      settingsError = errorText(e);
      settingsStatus = '';
    }
  }
</script>

<svelte:head><title>say · YTP Machine</title></svelte:head>

<TopBar />

<main>
  <Composer
    bind:text
    bind:opts
    bind:captions
    bind:tweaksOpen
    {busy}
    {status}
    {statusError}
    {progress}
    {corpusName}
    voices={voiceNames}
    {vocab}
    {noises}
    onsubmit={() => void generate()}
  >
    {#snippet actions()}
      {#if busy && jobId}
        <button type="button" class="ghost" onclick={cancel} title="Stop this job">Cancel</button>
      {/if}
      {#if $can('studio.use')}
        <button type="button" class="ghost" disabled={opening} onclick={openInStudio} title="Continue this sentence on the Studio timeline">
          {opening ? 'Opening…' : 'Open in Studio'}
        </button>
      {/if}
    {/snippet}
  </Composer>

  {#if currentResult?.warnings?.length}
    <ul class="warnings">
      {#each currentResult.warnings as w, i (i)}<li>{w}</li>{/each}
    </ul>
  {/if}

  {#if currentResult?.url}
    <div bind:this={resultWrap}>
      {#key currentResult.url}
        <ResultCard
          src={currentResult.url}
          text={currentResult.text}
          corpus={currentResult.corpus ?? corpusName}
          activeCorpus={corpusName}
          seed={currentResult.seed ?? ''}
          {words}
          {summary}
          onagain={again}
          onsame={same}
          onstatus={(msg, isErr) => {
            status = msg;
            statusError = Boolean(isErr);
          }}
          onmissing={dropMissingFromHistory}
        />
      {/key}
    </div>
  {/if}

  <History
    items={$history}
    currentUrl={currentResult?.url ?? ''}
    onplay={playPast}
    onuse={useHistoryText}
    onclear={() => history.set([])}
  />
</main>

<footer>
  <div class="foot-row">
    <span>
      {#if stats}
        <b>{stats.clips.toLocaleString()}</b> clips · <b>{stats.words.toLocaleString()}</b> words · <b>{stats.sources.toLocaleString()}</b> videos
      {/if}
    </span>
    {#if $can('settings.manage')}
      <button type="button" class="linkish" onclick={() => void openServerSettings()} title="Server & Encoder Settings">
        ⚙ server settings
      </button>
    {/if}
  </div>
</footer>

{#if settingsOpen}
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div class="modal-backdrop" onclick={(e) => { if (e.target === e.currentTarget) settingsOpen = false; }}>
    <div class="modal-card" role="dialog" aria-label="Server Settings">
      <div class="modal-head">
        <h3>Server Settings</h3>
        <button type="button" class="linkish close-x" onclick={() => (settingsOpen = false)} aria-label="Close">&times;</button>
      </div>
      {#if settingsLoading}
        <p class="hint">loading server settings…</p>
      {:else}
        <div class="modal-body">
          <label class="modal-row">
            <span>Video Encoder</span>
            <select bind:value={cfgEncoder}>
              {#each encoderChoices as ec (ec.name)}
                <option value={ec.name} disabled={!ec.available}>
                  {encoderLabel(ec.name)}{!ec.available ? ' (unavailable)' : ''}
                </option>
              {/each}
            </select>
          </label>
          <label class="modal-row">
            <span>Concurrent Workers</span>
            <input type="number" min="1" max="8" bind:value={cfgWorkers} class="num" />
          </label>
          <label class="modal-row">
            <span>Clip Cache Limit (MB)</span>
            <input type="number" min="0" max="100000" step="50" bind:value={cfgCacheMb} class="num" />
          </label>
          {#if adminCfg && adminCfg.clip_cache_mb !== undefined}
            <div class="modal-meta">
              <span>Word Clip Cache</span>
              <span>{adminCfg.clip_cache_mb} MB / {adminCfg.clip_cache_max_mb ?? cfgCacheMb} MB</span>
            </div>
          {/if}
          {#if queueCfg}
            <div class="modal-meta">
              <span>Queue</span>
              <span>{queueCfg.running} running · {queueCfg.queued} queued</span>
            </div>
          {/if}
          {#if settingsError}<div class="err">{settingsError}</div>{/if}
          {#if settingsStatus}<div class="ok">{settingsStatus}</div>{/if}
          <div class="modal-foot">
            <button type="button" class="ghost" onclick={() => void reloadServerCaches()}>reload caches</button>
            <button type="button" class="primary" disabled={settingsSaving} onclick={() => void saveServerSettings()}>
              {settingsSaving ? 'Saving…' : 'Save'}
            </button>
          </div>
        </div>
      {/if}
    </div>
  </div>
{/if}

<style>
  main {
    width: min(760px, 100% - 2rem);
    margin: clamp(1.25rem, 5vh, 3rem) auto 3rem;
    display: flex; flex-direction: column; gap: 1rem;
  }
  .warnings { margin: 0; padding: 0 .5rem; list-style: none; color: var(--amber); font-size: .74rem; display: flex; flex-direction: column; gap: .2rem; }
  footer { text-align: center; color: #3c3c43; font-size: .7rem; padding: 0 1rem 2rem; line-height: 1.9; }
  footer b { color: var(--dim); font-weight: 500; }
  .foot-row { width: min(760px, 100% - 2rem); margin: 0 auto; display: flex; align-items: center; justify-content: center; gap: 1rem; flex-wrap: wrap; }

  .modal-backdrop {
    position: fixed; inset: 0; background: rgba(0, 0, 0, .7); z-index: 100;
    display: flex; align-items: center; justify-content: center; padding: 1rem;
  }
  .modal-card {
    background: #18181b; border: 1px solid var(--line-2); border-radius: 12px;
    padding: 1.25rem; width: min(92vw, 380px); box-shadow: 0 20px 40px rgba(0, 0, 0, .6);
  }
  .modal-head { display: flex; justify-content: space-between; align-items: center; margin-bottom: 1rem; }
  .modal-head h3 { margin: 0; font-size: 1rem; font-weight: 600; color: var(--text); }
  .close-x { font-size: 1.3rem; line-height: 1; text-decoration: none; }
  .modal-body { display: flex; flex-direction: column; gap: .9rem; font-size: .82rem; }
  .modal-row { display: flex; justify-content: space-between; align-items: center; gap: .75rem; color: var(--muted); }
  .modal-row .num { width: 5rem; text-align: center; }
  .modal-meta { display: flex; justify-content: space-between; align-items: center; color: var(--dim); font-size: .75rem; }
  .modal-foot { display: flex; justify-content: space-between; align-items: center; gap: .5rem; margin-top: .35rem; }
</style>
