<script lang="ts">
  import { onDestroy, onMount, tick } from 'svelte';
  import {
    api,
    ApiError,
    errorText,
    type SynthInfoResponse,
    type SynthResult,
    type SynthWordSpan
  } from '#lib/api.ts';
  import { can } from '#lib/auth.ts';
  import { persisted, storage } from '#lib/store.ts';
  import type { JobRecord, JobState, MidiEntry } from '#lib/types.ts';
  import { corpora, selectedVoice } from '#lib/voice.ts';
  import { jobEvents, subscribeTopic } from '#lib/ws.ts';
  import TopBar from '#lib/components/TopBar.svelte';

  const MAX_TEXT = 4000;

  interface SliderDef {
    key: keyof SynthOptions;
    name: string;
    min: number;
    max: number;
    step: number;
    def: number;
    sing?: boolean;
    fmt: (v: number) => string;
    hint: string;
  }

  interface SynthOptions {
    tone: string;
    seed: string;
    speed: number;
    guidance: number;
    steps: number;
    sing: boolean;
    vocode: boolean;
    sing_amount: number;
    sing_vibrato: number;
    sing_cute: number;
    sing_key: number;
    sing_shape: number;
    sing_midi: string;
    sing_part: string;
  }

  const SLIDERS: SliderDef[] = [
    { key: 'speed', name: 'speaking pace', min: 0.5, max: 1.8, step: 0.05, def: 1.0, fmt: (v) => `${v.toFixed(2)}×`, hint: 'Overall speaking speed while keeping natural pitch and formants.' },
    { key: 'guidance', name: 'expressiveness (CFG)', min: 1.0, max: 5.0, step: 0.25, def: 3.0, fmt: (v) => v.toFixed(2), hint: 'Classifier-free guidance strength. Higher locks tighter to speaker timbre & accent; lower is softer.' },
    { key: 'steps', name: 'quality steps', min: 4, max: 16, step: 1, def: 8, fmt: (v) => `${Math.round(v)} steps`, hint: 'Flow-matching ODE steps. 8 is crisp and fast on CPU; 4 is fastest; 12-16 is maximum studio detail.' },
    { key: 'sing_amount', name: 'tune strength', min: 0, max: 1, step: 0.05, def: 1, sing: true, fmt: (v) => (v >= 1 ? 'hard-tuned' : v <= 0 ? 'as spoken' : `${Math.round(v * 100)}%`), hint: 'How strongly each word locks onto the melody note.' },
    { key: 'sing_vibrato', name: 'vibrato', min: 0, max: 1, step: 0.05, def: 0, sing: true, fmt: (v) => (v ? `${v.toFixed(2)} st` : 'none'), hint: 'Natural singer vibrato on sustained syllables.' },
    { key: 'sing_cute', name: 'cute formant', min: 0, max: 1, step: 0.05, def: 0, sing: true, fmt: (v) => (v ? `${Math.round(v * 100)}%` : 'as recorded'), hint: 'Shifts pitch and vocal tract brightness upward.' },
    { key: 'sing_key', name: 'key', min: 0, max: 11, step: 1, def: 0, sing: true, fmt: (v) => ['C', 'C♯', 'D', 'E♭', 'E', 'F', 'F♯', 'G', 'A♭', 'A', 'B♭', 'B'][Math.round(v)] || 'C', hint: 'Musical key for the melody shape.' },
    { key: 'sing_shape', name: 'tune shape', min: 0, max: 4, step: 1, def: 0, sing: true, fmt: (v) => ['up and down', 'rising', 'falling', 'wandering', 'twinkle twinkle'][Math.round(v)] || 'up and down', hint: 'Built-in melody contour when no MIDI file is selected.' }
  ];

  const TOGGLES: { key: 'sing' | 'vocode'; name: string; def: boolean; hint: string }[] = [
    { key: 'sing', name: 'sing', def: false, hint: 'Pitch-tune synthesized words onto a musical scale, tune shape, or MIDI melody.' },
    { key: 'vocode', name: 'vocoder', def: false, hint: 'Impose synthesized voice formants onto a rich stereo synth chord.' }
  ];

  const DEFAULTS: SynthOptions = {
    tone: 'auto',
    seed: '',
    speed: 1.0,
    guidance: 3.0,
    steps: 8,
    sing: false,
    vocode: false,
    sing_amount: 1,
    sing_vibrato: 0,
    sing_cute: 0,
    sing_key: 0,
    sing_shape: 0,
    sing_midi: '',
    sing_part: ''
  };

  const PRESETS: { name: string; opts: Partial<SynthOptions> }[] = [
    { name: 'natural', opts: {} },
    { name: 'storyteller', opts: { speed: 0.92, guidance: 3.25, steps: 10 } },
    { name: 'brisk', opts: { speed: 1.2, guidance: 3.0 } },
    { name: 'fast cpu', opts: { steps: 4, guidance: 2.75 } },
    { name: 'studio (12 steps)', opts: { steps: 12, guidance: 3.25 } },
    { name: 'sung', opts: { sing: true, speed: 0.9, sing_vibrato: 0.2 } },
    { name: 'miku', opts: { sing: true, sing_cute: 0.8, sing_vibrato: 0.3, sing_shape: 3 } },
    { name: 'robot choir', opts: { vocode: true, speed: 0.95 } }
  ];

  interface SpeakHistoryEntry extends SynthResult {
    text: string;
    at: number;
  }

  interface ParsedChipToken {
    kind: 'word' | 'noise' | 'pause';
    wordIdx?: number;
    raw: string;
    label: string;
    clean?: string;
    pitch?: string;
    vocode?: boolean;
    start: number;
    end: number;
  }

  interface SingMidiMeta {
    name: string;
    parts: { id: string; name: string; role: string }[];
  }

  let text = $state(storage.get('synth-draft', ''));
  let opts = $state<SynthOptions>({ ...DEFAULTS, ...storage.get<Partial<SynthOptions>>('synth-opts', {}) });
  let tweaksOpen = $state(storage.get('synth-tweaks-open', false));
  let singParts = $state<SingMidiMeta | null>(storage.get<SingMidiMeta | null>('synth-sing-parts', null));
  const history = persisted<SpeakHistoryEntry[]>('synth-history', []);

  $effect(() => storage.set('synth-draft', text));
  $effect(() => storage.set('synth-opts', opts));
  $effect(() => storage.set('synth-tweaks-open', tweaksOpen));
  $effect(() => storage.set('synth-sing-parts', singParts));

  const currentCorpus = $derived($corpora.find((c) => c.name === $selectedVoice) ?? $corpora[0]);
  const corpusName = $derived(currentCorpus?.name ?? '');

  // ── Synth info & ML sidecar readiness ─────────────────────────────────────
  let synthInfo = $state<SynthInfoResponse>({
    trained: false,
    mode: 'zero-shot',
    tones: [{ id: 'auto', label: 'auto (natural)' }],
    noises: {},
    train_command: ''
  });
  let sidecarUnavailable = $state('');
  let copiedCmd = $state(false);
  let infoSeq = 0;

  async function loadSynthInfo(voice: string) {
    const seq = ++infoSeq;
    sidecarUnavailable = '';
    try {
      const info = await api.synth.info(voice || undefined);
      if (seq !== infoSeq) return;
      synthInfo = info;
      if (info.available === false) {
        sidecarUnavailable = info.reason || 'Neural speech synthesis sidecar is not configured on this server.';
      }
      const tones = info.tones && info.tones.length ? info.tones : [{ id: 'auto', label: 'auto (natural)' }];
      if (!tones.some((t) => t.id === opts.tone)) {
        opts = { ...opts, tone: tones[0].id };
      }
    } catch (e) {
      if (seq !== infoSeq) return;
      if (e instanceof ApiError && (e.status === 503 || e.status === 501 || e.status === 404)) {
        sidecarUnavailable = e.message || 'Neural speech synthesis sidecar is unavailable on this server.';
      } else {
        sidecarUnavailable = errorText(e);
      }
    }
  }

  $effect(() => {
    void loadSynthInfo(corpusName);
  });

  const tones = $derived(
    synthInfo.tones && synthInfo.tones.length ? synthInfo.tones : [{ id: 'auto', label: 'auto (natural)' }]
  );
  const noiseKeys = $derived(Object.keys(synthInfo.noises || {}));
  const tuned = $derived(Boolean(opts.sing || opts.vocode));
  const mainSliders = SLIDERS.filter((s) => !s.sing);
  const singSliders = SLIDERS.filter((s) => s.sing);

  function matchesPreset(p: { opts: Partial<SynthOptions> }): boolean {
    return (Object.keys(DEFAULTS) as (keyof SynthOptions)[]).every((k) => {
      if (k === 'tone' || k === 'seed') return true;
      return (k in p.opts ? p.opts[k] : DEFAULTS[k]) === opts[k];
    });
  }
  const hasCustom = $derived(!matchesPreset(PRESETS[0]) || Boolean(opts.seed));

  // ── MIDI tune picker ──────────────────────────────────────────────────────
  let midiLibrary = $state<MidiEntry[]>([]);
  let midiStatus = $state('');

  async function loadMidiLibrary() {
    if (!$can('generate.ytpmv')) return;
    try {
      midiLibrary = await api.ytpmv.library();
    } catch {
      /* optional */
    }
  }

  async function uploadMidi(e: Event & { currentTarget: HTMLInputElement }) {
    const f = e.currentTarget.files?.[0];
    if (!f) return;
    e.currentTarget.value = '';
    midiStatus = 'reading MIDI…';
    try {
      const res = await api.ytpmv.upload(f, corpusName || undefined);
      const parts = (res.parts || []).filter((p) => !p.is_drums && !String(p.role).startsWith('drums'));
      singParts = { name: f.name, parts: parts.map((p) => ({ id: p.id, name: p.name, role: p.role })) };
      opts = { ...opts, sing_midi: res.midi_id, sing_part: '' };
      midiStatus = f.name;
      await loadMidiLibrary();
    } catch (err) {
      midiStatus = errorText(err);
    }
  }

  async function selectLibraryMidi(mid: string) {
    if (!mid) {
      opts = { ...opts, sing_midi: '', sing_part: '' };
      midiStatus = '';
      return;
    }
    try {
      const res = await api.ytpmv.open(mid, corpusName || undefined);
      const parts = (res.parts || []).filter((p) => !p.is_drums && !String(p.role).startsWith('drums'));
      singParts = { name: res.title || mid, parts: parts.map((p) => ({ id: p.id, name: p.name, role: p.role })) };
      opts = { ...opts, sing_midi: mid, sing_part: '' };
      midiStatus = singParts.name;
    } catch (err) {
      midiStatus = errorText(err);
    }
  }

  // ── Token parsing & word pitch/vocode popover ─────────────────────────────
  const TOKEN_RE = /(\[[A-Za-z0-9_.\-=]+\]|\*[A-Za-z0-9_]+\*|\S+)/g;

  const parsedTokens = $derived.by<ParsedChipToken[]>(() => {
    const out: ParsedChipToken[] = [];
    let m: RegExpExecArray | null;
    TOKEN_RE.lastIndex = 0;
    let wordIdx = 0;
    while ((m = TOKEN_RE.exec(text)) !== null) {
      const tok = m[0];
      const start = m.index;
      const end = m.index + tok.length;
      if (/^\[([A-Za-z0-9_]+)(?:=[0-9.]+)?\]$/.test(tok) || /^\*([A-Za-z0-9_]+)\*$/.test(tok)) {
        const inner = tok.slice(1, -1).split('=')[0].toLowerCase();
        const isPause = ['pause', 'break', 'sil', 'silence'].includes(inner);
        out.push({ kind: isPause ? 'pause' : 'noise', raw: tok, label: tok, start, end });
        continue;
      }
      let rest = tok;
      let vocode = false;
      let pitch = '';
      const fxM = rest.match(/^(.*?)\{([^}]*)\}([,.;:!?]*)$/);
      if (fxM) {
        if (fxM[2].toLowerCase().includes('vocode')) vocode = true;
        rest = fxM[1] + fxM[3];
      }
      const mkM = rest.match(/^(.*?)\^([+-]?\d+|[A-Ga-g][#b]?\d)([,.;:!?]*)$/);
      if (mkM) {
        pitch = mkM[2];
        rest = mkM[1] + mkM[3];
      }
      const clean = rest.replace(/^["'([{]+|[,.;:!?"')\]}]+$/g, '');
      if (!clean || !/[A-Za-z0-9]/.test(clean)) continue;
      out.push({ kind: 'word', wordIdx: wordIdx++, raw: tok, label: clean, clean, pitch, vocode, start, end });
    }
    return out;
  });

  const maxChips = 60;
  const shownTokens = $derived(parsedTokens.slice(0, maxChips));
  const charCount = $derived(text.length);

  let textarea = $state<HTMLTextAreaElement>();
  let popIdx = $state(-1);
  let popEl = $state<HTMLDivElement>();
  let popPos = $state({ left: 16, top: 100 });

  const popToken = $derived(popIdx >= 0 ? parsedTokens[popIdx] : undefined);
  const popSemi = $derived(popToken && /^[+-]?\d+$/.test(popToken.pitch ?? '') ? Number(popToken.pitch) : 0);
  const popVocode = $derived(Boolean(popToken?.vocode));

  async function openWordPop(e: MouseEvent, idx: number) {
    const tok = parsedTokens[idx];
    if (!tok || tok.kind !== 'word') return;
    const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
    popIdx = idx;
    await tick();
    popPos = {
      top: Math.min(window.innerHeight - 170, rect.bottom + 8),
      left: Math.max(12, Math.min(window.innerWidth - 340, rect.left))
    };
  }

  function applyTokenEdit(tokIdx: number, newPitch: string, newVocode: boolean) {
    const t = parsedTokens[tokIdx];
    if (!t || t.kind !== 'word' || !t.clean) return;
    const leadM = t.raw.match(/^([\"'([{]*)(.*?)([,.;:!?\"')\]}]*)$/);
    const lead = leadM ? leadM[1] : '';
    const trail = leadM ? leadM[3] : '';
    let core = t.clean;
    if (newPitch) core += `^${newPitch}`;
    if (newVocode) core += '{vocode}';
    const replacement = lead + core + trail;
    text = text.slice(0, t.start) + replacement + text.slice(t.end);
  }

  async function insertTag(tag: string) {
    const start = textarea?.selectionStart ?? text.length;
    const end = textarea?.selectionEnd ?? start;
    const before = text.slice(0, start);
    const after = text.slice(end);
    const padL = before && !/\s$/.test(before) ? ' ' : '';
    const padR = after && !/^\s/.test(after) ? ' ' : ' ';
    text = before + padL + tag + padR + after;
    const caret = (before + padL + tag + padR).length;
    await tick();
    if (textarea) {
      textarea.focus();
      textarea.setSelectionRange(caret, caret);
    }
  }

  async function copyTrainCmd() {
    const cmd = synthInfo.train_command;
    if (!cmd) return;
    try {
      await navigator.clipboard.writeText(cmd);
      copiedCmd = true;
      window.setTimeout(() => (copiedCmd = false), 1600);
    } catch {
      /* ignore */
    }
  }

  // ── Job submission, polling, WS, cancellation ─────────────────────────────
  let activeJobId = $state<string | null>(null);
  let status = $state('');
  let statusError = $state(false);
  let busy = $state(false);
  let submittedText = '';
  let currentResult = $state<SynthResult | null>(null);

  const progress = $derived.by<number | null>(() => {
    if (!busy) return null;
    const ev = activeJobId ? $jobEvents[activeJobId] : undefined;
    return ev ? ev.progress : -1;
  });

  const terminal = (s: JobState) => s === 'done' || s === 'failed' || s === 'cancelled';

  function extractResultFromJob(j: JobRecord): SynthResult {
    const rep = (j.report ?? {}) as Record<string, unknown>;
    const words = Array.isArray(rep.words)
      ? (rep.words as SynthWordSpan[])
      : (j.timeline ?? []).map((s) => ({
          i: s.i,
          word: j.report?.tokens?.[s.i]?.shown ?? j.report?.tokens?.[s.i]?.word ?? '',
          start: s.start,
          end: s.end
        }));
    const playUrl = (rep.audio_url as string | undefined) || (rep.mp3_url as string | undefined) || (rep.wav_url as string | undefined) || j.result_url;
    return {
      audio_url: playUrl,
      wav_url: (rep.wav_url as string | undefined) || j.result_url,
      mp3_url: (rep.mp3_url as string | undefined) ?? null,
      duration: (rep.duration as number | undefined) ?? j.duration,
      words,
      waveform: Array.isArray(rep.waveform) ? (rep.waveform as number[]) : undefined,
      corpus: (rep.corpus as string | undefined) || j.voice,
      corpus_name: (rep.corpus_name as string | undefined) || j.voice,
      mode: (rep.mode as string | undefined) || synthInfo.mode || 'zero-shot',
      tone_used: (rep.tone_used as string | undefined) || String(j.options?.tone || opts.tone || 'auto'),
      seed: (rep.seed as string | undefined) ?? (typeof j.options?.seed === 'string' ? j.options.seed : ''),
      took: rep.took as number | undefined
    };
  }

  async function refreshJob(id: string) {
    try {
      const j = await api.jobs.get(id);
      if (id !== activeJobId) return;
      if (!terminal(j.state)) {
        status = j.message ?? j.state;
        return;
      }
      busy = false;
      activeJobId = null;
      if (j.state === 'cancelled') {
        statusError = false;
        status = 'Cancelled.';
        return;
      }
      if (j.state === 'failed') {
        statusError = true;
        status = j.error || 'Synthesis failed.';
        return;
      }
      statusError = false;
      status = '';
      const res = extractResultFromJob(j);
      void presentResult(res, submittedText || j.text, true, true);
    } catch (e) {
      if (id !== activeJobId) return;
      if (e instanceof ApiError && (e.status === 404 || e.status === 401 || e.status === 403)) {
        busy = false;
        activeJobId = null;
        statusError = true;
        status = errorText(e);
      }
    }
  }

  $effect(() => {
    const id = activeJobId;
    const ev = id ? $jobEvents[id] : undefined;
    if (!id || !ev) return;
    if (!terminal(ev.state)) {
      status = ev.message ?? ev.state;
    } else {
      void refreshJob(id);
    }
  });

  $effect(() => {
    const id = activeJobId;
    if (!id || !busy) return;
    const t = window.setInterval(() => void refreshJob(id), 450);
    return () => window.clearInterval(t);
  });

  async function runSpeak(seedOverride: string | null = null) {
    const said = text.trim();
    if (!said || said.length > MAX_TEXT || busy) return;
    const reqOpts: Record<string, unknown> = { ...opts };
    if (seedOverride !== null) reqOpts.seed = seedOverride;
    busy = true;
    submittedText = said;
    statusError = false;
    status = 'submitting…';
    activeJobId = null;
    try {
      const res = await api.synth.generate({
        text: said,
        options: reqOpts,
        voice: corpusName || undefined,
        corpus: corpusName || undefined
      });
      const jid = res.job_id || res.id;
      if (jid) {
        activeJobId = jid;
        subscribeTopic(`job:${jid}`);
        status = 'waiting in queue…';
        void refreshJob(jid);
      } else if (res.audio_url || res.wav_url || res.mp3_url) {
        busy = false;
        status = '';
        void presentResult(res as SynthResult, said, true, true);
      } else {
        busy = false;
        statusError = true;
        status = 'unexpected server response';
      }
    } catch (e) {
      busy = false;
      statusError = true;
      if (e instanceof ApiError && (e.status === 503 || e.status === 501)) {
        sidecarUnavailable = e.message || 'Neural speech synthesis sidecar is unavailable.';
      }
      status = errorText(e);
    }
  }

  async function cancelSpeak() {
    if (!activeJobId) return;
    status = 'Cancelling…';
    try {
      await api.jobs.cancel(activeJobId);
    } catch (e) {
      statusError = true;
      status = errorText(e);
      return;
    }
    if (activeJobId) void refreshJob(activeJobId);
  }

  // ── Audio Player & Waveform Scrubber ──────────────────────────────────────
  let audioEl = $state<HTMLAudioElement>();
  let waveCanvas = $state<HTMLCanvasElement>();
  let isPlaying = $state(false);
  let curSec = $state(0);
  let totSec = $state(0);
  let activeWordIdx = $state(-1);
  let hoverRatio = -1;
  let draggingWave = false;
  let rafId = 0;

  function fmtSec(sec: number): string {
    const s = Math.max(0, Number(sec) || 0);
    const m = Math.floor(s / 60);
    const r = (s - m * 60).toFixed(1).padStart(4, '0');
    return `${m}:${r}`;
  }

  async function computeWaveformFromUrl(url: string): Promise<number[] | null> {
    try {
      const resp = await fetch(url, { credentials: 'include' });
      if (!resp.ok) return null;
      const buf = await resp.arrayBuffer();
      const AudioCtx = window.AudioContext || (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext;
      if (!AudioCtx) return null;
      const ctx = new AudioCtx();
      try {
        const decoded = await ctx.decodeAudioData(buf);
        const ch = decoded.getChannelData(0);
        const bins = 140;
        const step = Math.max(1, Math.floor(ch.length / bins));
        const peaks: number[] = [];
        let maxPeak = 0;
        for (let i = 0; i < bins; i++) {
          const lo = i * step;
          const hi = Math.min(ch.length, lo + step);
          let p = 0;
          for (let j = lo; j < hi; j++) {
            const a = Math.abs(ch[j]);
            if (a > p) p = a;
          }
          peaks.push(p);
          if (p > maxPeak) maxPeak = p;
        }
        return maxPeak > 0 ? peaks.map((p) => p / maxPeak) : peaks;
      } finally {
        void ctx.close();
      }
    } catch {
      return null;
    }
  }

  async function presentResult(res: SynthResult, sourceText: string, autoplay: boolean, saveHistory: boolean) {
    currentResult = res;
    if (saveHistory) {
      const item: SpeakHistoryEntry = { ...res, text: sourceText, at: Date.now() };
      history.update((h) => [item, ...h.filter((x) => x.audio_url !== item.audio_url || x.at !== item.at)].slice(0, 40));
    }
    await tick();
    const playUrl = res.audio_url || res.mp3_url || res.wav_url || '';
    if (audioEl && playUrl) {
      audioEl.src = playUrl;
      audioEl.load();
      curSec = 0;
      totSec = res.duration || 0;
      drawWaveform();
      if (autoplay) void audioEl.play().catch(() => {});
    }
    if ((!res.waveform || !res.waveform.length) && playUrl) {
      const computed = await computeWaveformFromUrl(playUrl);
      if (computed && currentResult === res) {
        currentResult = { ...res, waveform: computed };
        drawWaveform();
      }
    }
  }

  function drawWaveform() {
    if (!waveCanvas) return;
    const dpr = window.devicePixelRatio || 1;
    const rect = waveCanvas.getBoundingClientRect();
    const w = Math.max(200, Math.floor(rect.width || 640));
    const h = Math.max(36, Math.floor(rect.height || 56));
    if (waveCanvas.width !== w * dpr || waveCanvas.height !== h * dpr) {
      waveCanvas.width = w * dpr;
      waveCanvas.height = h * dpr;
    }
    const ctx = waveCanvas.getContext('2d');
    if (!ctx) return;
    ctx.save();
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, w, h);

    const peaks = currentResult?.waveform?.length ? currentResult.waveform : new Array<number>(120).fill(0.08);
    const dur = audioEl && Number.isFinite(audioEl.duration) && audioEl.duration > 0 ? audioEl.duration : currentResult?.duration || 1;
    const prog = dur > 0 ? Math.min(1, Math.max(0, (audioEl?.currentTime || 0) / dur)) : 0;

    const n = peaks.length;
    const step = w / n;
    const barW = Math.max(1.5, step * 0.66);
    const mid = h / 2;

    for (let i = 0; i < n; i++) {
      const x = i * step + (step - barW) * 0.5;
      const amp = Math.max(0.06, Math.min(1, Number(peaks[i]) || 0));
      const bh = amp * (h * 0.84);
      const ratio = (i + 0.5) / n;
      ctx.fillStyle = ratio <= prog ? '#ffe500' : hoverRatio >= 0 && ratio <= hoverRatio ? '#585864' : '#2c2c34';
      ctx.beginPath();
      if (ctx.roundRect) ctx.roundRect(x, mid - bh / 2, barW, bh, 2);
      else ctx.rect(x, mid - bh / 2, barW, bh);
      ctx.fill();
    }
    ctx.restore();
  }

  function syncActiveWord() {
    const t = audioEl?.currentTime || 0;
    const dur = audioEl && Number.isFinite(audioEl.duration) && audioEl.duration > 0 ? audioEl.duration : currentResult?.duration || 0;
    curSec = t;
    totSec = dur;
    drawWaveform();
    const spans = currentResult?.words || [];
    let found = -1;
    if (audioEl && !audioEl.paused) {
      for (let i = 0; i < spans.length; i++) {
        if (t >= spans[i].start - 0.02 && t < spans[i].end + 0.03) {
          found = i;
          break;
        }
      }
    }
    activeWordIdx = found;
    if (audioEl && !audioEl.paused) {
      rafId = requestAnimationFrame(syncActiveWord);
    } else {
      rafId = 0;
    }
  }

  function seekWave(e: PointerEvent) {
    if (!waveCanvas || !audioEl?.src) return;
    const rect = waveCanvas.getBoundingClientRect();
    const ratio = Math.min(1, Math.max(0, (e.clientX - rect.left) / Math.max(1, rect.width)));
    const dur = Number.isFinite(audioEl.duration) && audioEl.duration > 0 ? audioEl.duration : currentResult?.duration || 0;
    if (dur > 0) {
      audioEl.currentTime = ratio * dur;
      syncActiveWord();
    }
  }

  function jumpToWord(w: SynthWordSpan) {
    if (!audioEl) return;
    audioEl.currentTime = Math.max(0, w.start);
    void audioEl.play().catch(() => {});
  }

  // ── History search & actions ──────────────────────────────────────────────
  let histQuery = $state('');
  const filteredHistory = $derived.by(() => {
    const q = histQuery.trim().toLowerCase();
    const list = $history;
    if (!q) return list;
    return list.filter(
      (h) => (h.text || '').toLowerCase().includes(q) || (h.corpus_name || h.corpus || '').toLowerCase().includes(q)
    );
  });

  function loadHistoryItem(h: SpeakHistoryEntry) {
    text = h.text || '';
    if (h.corpus && $corpora.some((c) => c.name === h.corpus)) {
      selectedVoice.set(h.corpus);
    }
    if (h.tone_used) opts = { ...opts, tone: h.tone_used };
    textarea?.focus();
  }

  onMount(() => {
    void loadMidiLibrary();
    const onDocClick = (e: MouseEvent) => {
      if (popIdx < 0) return;
      const target = e.target as HTMLElement | null;
      if (target && (target.closest('.word-pop') || target.closest('button[data-tok]'))) return;
      popIdx = -1;
    };
    const onResize = () => drawWaveform();
    document.addEventListener('click', onDocClick);
    window.addEventListener('resize', onResize);
    return () => {
      document.removeEventListener('click', onDocClick);
      window.removeEventListener('resize', onResize);
    };
  });

  onDestroy(() => {
    if (rafId) cancelAnimationFrame(rafId);
  });
</script>

<svelte:head><title>speak · YTP Machine</title></svelte:head>

<TopBar>
  <span class="mode-badge" class:trained={synthInfo.trained} class:zeroshot={!synthInfo.trained} title="Voice synthesis mode">
    <i></i>
    <span>{sidecarUnavailable ? 'sidecar unavailable' : synthInfo.trained ? 'fine-tuned voice' : 'zero-shot voice'}</span>
  </span>
</TopBar>

<main>
  {#if sidecarUnavailable}
    <section class="card unavailable-banner" role="alert">
      <b>Neural speech synthesis is not available on this server</b>
      <span>{sidecarUnavailable}</span>
      <span class="hint">Configure the Python ML sidecar (`YTP_PYTHON` with torch/vocos) to enable neural voice cloning on <code>/speak</code>.</span>
    </section>
  {/if}

  <section class="card composer">
    <div class="voice-banner">
      {#if synthInfo.trained && synthInfo.voice}
        {@const v = synthInfo.voice}
        <span>
          <b>Fine-tuned accent &amp; voice adapter active</b>
          (LoRA rank {v.rank || 16}{v.utterances ? ` · ${Number(v.utterances).toLocaleString()} utterances` : ''}{v.hours ? ` · ${v.hours}h audio` : ''})
        </span>
      {:else}
        <span><b>Zero-shot voice &amp; accent cloning active</b>{synthInfo.train_command ? ' · Train an adapter for deeper accent & cadence:' : ''}</span>
        {#if synthInfo.train_command}
          <button type="button" class="cmd-copy" onclick={() => void copyTrainCmd()} title="Click to copy offline LoRA fine-tuning command">
            {copiedCmd ? 'copied command ✓' : synthInfo.train_command}
          </button>
        {/if}
      {/if}
    </div>

    <form
      autocomplete="off"
      onsubmit={(e) => {
        e.preventDefault();
        void runSpeak(null);
      }}
    >
      <div class="input-wrap">
        <textarea
          id="text-input"
          bind:this={textarea}
          rows="3"
          spellcheck="false"
          aria-label="Text to speak"
          placeholder="type anything for this voice to speak naturally in its own accent…"
          bind:value={text}
          onkeydown={(e) => {
            if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
              e.preventDefault();
              void runSpeak(null);
            }
          }}
        ></textarea>
      </div>

      <div class="chips" aria-live="polite">
        {#each shownTokens as t, idx (`${t.start}:${t.label}:${idx}`)}
          {#if t.kind === 'noise' || t.kind === 'pause'}
            <span class="chip {t.kind}">{t.label}</span>
          {:else}
            <button
              type="button"
              class="chip"
              class:marked={Boolean(t.pitch || t.vocode)}
              data-tok={idx}
              title="Click to adjust pitch or vocoder on this word"
              onclick={(e) => void openWordPop(e, idx)}
            >
              {t.clean}{#if t.pitch}<span class="note">^{t.pitch}</span>{/if}{#if t.vocode}<span class="vo">vocode</span>{/if}
            </button>
          {/if}
        {/each}
        {#if parsedTokens.length > maxChips}
          <span class="chip pause">+{parsedTokens.length - maxChips} more</span>
        {/if}
      </div>

      <div class="tone-row">
        <span class="lbl">delivery</span>
        <div class="tone-list">
          {#each tones as t (t.id)}
            <button
              type="button"
              class="tone-pill"
              class:on={opts.tone === t.id}
              title="{t.label}{t.clips ? ` (${t.clips})` : ''}"
              onclick={() => (opts = { ...opts, tone: t.id })}
            >
              {t.label}
            </button>
          {/each}
        </div>
      </div>

      <div class="bar">
        <div class="left">
          <button
            type="button"
            class="ghost tweak"
            aria-expanded={tweaksOpen}
            aria-controls="synth-tweaks"
            onclick={() => (tweaksOpen = !tweaksOpen)}
          >
            <span aria-hidden="true">⚙</span> controls
            <span class="dot" class:shown={hasCustom} title="changed from defaults"></span>
          </button>
          <span class="meter" class:warn={charCount > MAX_TEXT * 0.85}>
            {#if charCount > 0}<b>{charCount.toLocaleString()}</b> / {MAX_TEXT.toLocaleString()}{/if}
          </span>
        </div>
        <button
          type="submit"
          class="go"
          disabled={!parsedTokens.length || charCount > MAX_TEXT || busy || Boolean(sidecarUnavailable)}
        >
          SPEAK<kbd>Ctrl ↵</kbd>
        </button>
      </div>

      <div class="tweaks" class:open={tweaksOpen} id="synth-tweaks">
        <div class="inner">
          <div class="body">
            <div class="presets" role="group" aria-label="Presets">
              {#each PRESETS as p (p.name)}
                <button
                  type="button"
                  class:on={matchesPreset(p)}
                  onclick={() => (opts = { ...DEFAULTS, ...p.opts, tone: opts.tone })}
                >
                  {p.name}
                </button>
              {/each}
            </div>

            <div class="sliders">
              {#each mainSliders as o (o.key)}
                {@const val = Number(opts[o.key] ?? o.def)}
                <label class="slider" title={o.hint}>
                  <span class="name">{o.name}</span><output>{o.fmt(val)}</output>
                  <input
                    type="range"
                    min={o.min}
                    max={o.max}
                    step={o.step}
                    value={val}
                    style:--p={`${((val - o.min) / (o.max - o.min)) * 100}%`}
                    oninput={(e) => (opts = { ...opts, [o.key]: Number(e.currentTarget.value) })}
                  />
                </label>
              {/each}
            </div>

            <div class="toggles-row">
              <div class="toggles">
                {#each TOGGLES as o (o.key)}
                  <label class="switch" title={o.hint}>
                    <input
                      type="checkbox"
                      checked={Boolean(opts[o.key])}
                      onchange={(e) => (opts = { ...opts, [o.key]: e.currentTarget.checked })}
                    />
                    <span class="track"></span>
                    {o.name}
                  </label>
                {/each}
              </div>
              <label class="seed-wrap" title="Optional seed for repeatable phrasing & noise picks">
                seed
                <input
                  type="text"
                  placeholder="random"
                  maxlength="32"
                  value={opts.seed}
                  oninput={(e) => (opts = { ...opts, seed: e.currentTarget.value.replace(/[^\w.-]/g, '').slice(0, 32) })}
                />
              </label>
            </div>

            {#if tuned}
              <div class="sing-panel">
                <div class="section-label" style="margin:0">singing &amp; chord vocoder</div>
                <div class="sliders">
                  {#each singSliders as o (o.key)}
                    {@const val = Number(opts[o.key] ?? o.def)}
                    <label class="slider" title={o.hint}>
                      <span class="name">{o.name}</span><output>{o.fmt(val)}</output>
                      <input
                        type="range"
                        min={o.min}
                        max={o.max}
                        step={o.step}
                        value={val}
                        style:--p={`${((val - o.min) / (o.max - o.min)) * 100}%`}
                        oninput={(e) => (opts = { ...opts, [o.key]: Number(e.currentTarget.value) })}
                      />
                    </label>
                  {/each}
                </div>
                <div class="sing-midi">
                  <label title="Upload a MIDI file to sing its melody">
                    upload MIDI
                    <input type="file" accept=".mid,.midi,audio/midi" onchange={uploadMidi} />
                  </label>
                  {#if midiLibrary.length > 0}
                    <select
                      title="Or choose an uploaded MIDI from the YTPMV library"
                      value={opts.sing_midi}
                      onchange={(e) => void selectLibraryMidi(e.currentTarget.value)}
                    >
                      <option value="">or pick library MIDI…</option>
                      {#each midiLibrary as s (s.midi_id)}
                        <option value={s.midi_id}>{s.title || s.midi_id}</option>
                      {/each}
                    </select>
                  {/if}
                  {#if opts.sing_midi && singParts && singParts.parts.length > 0}
                    <select
                      title="Which track of the MIDI carries the melody"
                      value={opts.sing_part}
                      onchange={(e) => (opts = { ...opts, sing_part: e.currentTarget.value })}
                    >
                      <option value="">lead melody</option>
                      {#each singParts.parts as p (p.id)}
                        <option value={p.id}>{p.name} ({p.role})</option>
                      {/each}
                    </select>
                  {/if}
                  {#if opts.sing_midi || midiStatus}
                    <span class="hint">{midiStatus || singParts?.name || opts.sing_midi}</span>
                  {/if}
                  {#if opts.sing_midi}
                    <button type="button" class="linkish" onclick={() => { opts = { ...opts, sing_midi: '', sing_part: '' }; midiStatus = ''; }}>
                      use tune shape
                    </button>
                  {/if}
                </div>
                <div class="hint">
                  <b>Tip:</b> Click any word chip above to shift that word's pitch (e.g. <code>word^+3</code> or <code>word^A3</code>) or toggle <code>{'{vocode}'}</code> on it.
                </div>
              </div>
            {/if}

            <div class="drawer-foot">
              <span>Flow-matching neural TTS conditioned on real corpus recordings &amp; accent</span>
              <button type="button" class="linkish" onclick={() => (opts = { ...DEFAULTS })}>reset controls</button>
            </div>
          </div>
        </div>
      </div>

      <div class="helpers">
        <span>insert:</span>
        <button type="button" onclick={() => void insertTag('[breath]')} title="Natural room-air breath intake">[breath]</button>
        <button type="button" onclick={() => void insertTag('[pause]')} title="360ms phrase pause">[pause]</button>
        <button type="button" onclick={() => void insertTag('[pause=0.7]')} title="700ms dramatic beat">[pause=0.7]</button>
        {#if noiseKeys.length > 0}
          <span class="noise-wrap">
            <span>· speaker sounds:</span>
            {#each noiseKeys.slice(0, 18) as k (k)}
              <button
                type="button"
                class="noise-tag"
                title="{synthInfo.noises?.[k] ?? 0} real clip(s) in corpus"
                onclick={() => void insertTag(`[${k}]`)}
              >
                [{k}]
              </button>
            {/each}
          </span>
        {/if}
      </div>
    </form>

    {#if progress !== null}
      <div class="progress" class:indeterminate={progress < 0}>
        <div class="track"><div class="progress-bar" style:width={progress >= 0 ? `${Math.round(progress * 100)}%` : undefined}></div></div>
      </div>
    {/if}
    <div class="status-row">
      <div class="status" class:error={statusError} role="status">{status}</div>
      {#if busy && activeJobId}
        <button type="button" class="ghost cancel-btn" onclick={cancelSpeak}>Cancel</button>
      {/if}
    </div>
  </section>

  {#if currentResult}
    {@const playUrl = currentResult.audio_url || currentResult.mp3_url || currentResult.wav_url || ''}
    {@const wavUrl = currentResult.wav_url || playUrl}
    {@const modeLabel = currentResult.mode === 'fine-tuned' ? 'fine-tuned' : 'zero-shot'}
    {@const toneLabel = currentResult.tone_used && currentResult.tone_used !== 'auto' ? ` · ${currentResult.tone_used}` : ''}
    <section class="card result">
      <div class="player-deck">
        <button
          type="button"
          class="play-btn"
          aria-label="Play or pause"
          onclick={() => {
            if (!audioEl?.src) return;
            if (audioEl.paused) void audioEl.play().catch(() => {});
            else audioEl.pause();
          }}
        >
          {isPlaying ? '❚❚' : '▶'}
        </button>
        <div class="wave-wrap">
          <canvas
            bind:this={waveCanvas}
            width="640"
            height="56"
            aria-label="Audio waveform scrubber"
            onpointerdown={(e) => {
              draggingWave = true;
              waveCanvas?.setPointerCapture?.(e.pointerId);
              seekWave(e);
            }}
            onpointermove={(e) => {
              if (!waveCanvas) return;
              const rect = waveCanvas.getBoundingClientRect();
              hoverRatio = Math.min(1, Math.max(0, (e.clientX - rect.left) / Math.max(1, rect.width)));
              if (draggingWave) seekWave(e);
              else drawWaveform();
            }}
            onpointerup={() => (draggingWave = false)}
            onpointerleave={() => {
              hoverRatio = -1;
              draggingWave = false;
              drawWaveform();
            }}
          ></canvas>
          <div class="time-row">
            <span>{fmtSec(curSec)}</span>
            <span>{fmtSec(totSec)}</span>
          </div>
        </div>
      </div>

      <audio
        bind:this={audioEl}
        preload="auto"
        hidden
        onplay={() => {
          isPlaying = true;
          rafId = requestAnimationFrame(syncActiveWord);
        }}
        onpause={() => {
          isPlaying = false;
          syncActiveWord();
        }}
        onended={() => {
          isPlaying = false;
          syncActiveWord();
        }}
        onloadedmetadata={() => {
          if (audioEl) totSec = audioEl.duration || currentResult?.duration || 0;
          drawWaveform();
        }}
      ></audio>

      {#if currentResult.words?.length}
        <div class="words">
          {#each currentResult.words as w, idx (idx)}
            <button
              type="button"
              class="word"
              class:now={activeWordIdx === idx}
              title="{w.start.toFixed(2)}s – {w.end.toFixed(2)}s"
              onclick={() => jumpToWord(w)}
            >
              {w.word}
            </button>
          {/each}
        </div>
      {/if}
      <div class="hint" style="padding:0 .1rem;">Click anywhere on the waveform or click a word to jump right to it.</div>

      <div class="result-bar">
        <span class="summary">
          {currentResult.corpus_name || currentResult.corpus || corpusName} ({modeLabel}{toneLabel}) · {(currentResult.duration || totSec || 0).toFixed(1)}s audio{currentResult.took ? ` in ${currentResult.took}s` : ''}
        </span>
        <div class="acts2">
          {#if currentResult.seed}
            <button type="button" class="btn" title="Re-synthesize with the exact same seed" onclick={() => void runSpeak(currentResult?.seed ?? '')}>
              ⟲ same
            </button>
          {/if}
          <button type="button" class="btn" title="Generate a fresh take with a new random seed" onclick={() => void runSpeak('')}>
            ↻ new take
          </button>
          {#if wavUrl}
            <a class="btn" href={wavUrl} download>⤓ .wav</a>
          {/if}
          {#if currentResult.mp3_url}
            <a class="btn primary" href={currentResult.mp3_url} download>⤓ .mp3</a>
          {/if}
        </div>
      </div>
    </section>
  {/if}

  {#if $history.length > 0}
    <section class="history">
      <div class="history-head">
        <h3>recent speech</h3>
        {#if $history.length >= 4}
          <input type="search" bind:value={histQuery} placeholder="search past lines…" aria-label="Search history" />
        {/if}
      </div>
      <div class="history-list">
        {#each filteredHistory.slice(0, 15) as h (`${h.audio_url ?? ''}:${h.at}`)}
          <div class="past">
            <button type="button" class="replay" title="Play this recording" onclick={() => void presentResult(h, h.text, true, false)}>
              <span class="play">▶</span>
              <span class="said">{h.text}</span>
              <span class="meta-tag">{h.corpus_name || h.corpus || 'voice'}</span>
            </button>
            <button type="button" class="use" title="Load text & voice into composer" onclick={() => loadHistoryItem(h)}>edit</button>
          </div>
        {/each}
      </div>
    </section>
  {/if}
</main>

<footer>
  <span>Neural flow-matching voice &amp; accent synthesis · 24 kHz Vocos audio</span>
</footer>

{#if popToken && popToken.kind === 'word'}
  <div class="word-pop" bind:this={popEl} style="top:{popPos.top}px;left:{popPos.left}px" role="dialog" aria-label="Word pitch and vocoder">
    <div class="head">
      <span>word: <b>{popToken.clean}</b></span>
      <button type="button" class="linkish" onclick={() => (popIdx = -1)}>close ✕</button>
    </div>
    <label class="slider">
      <span class="name">pitch shift</span>
      <output>{popSemi === 0 ? 'default' : `${popSemi > 0 ? '+' : ''}${popSemi} st`}</output>
      <input
        type="range"
        min="-12"
        max="12"
        step="1"
        value={popSemi}
        style:--p={`${((popSemi + 12) / 24) * 100}%`}
        oninput={(e) => {
          const v = Number(e.currentTarget.value);
          applyTokenEdit(popIdx, v === 0 ? '' : v > 0 ? `+${v}` : `${v}`, popVocode);
        }}
      />
    </label>
    <div style="display:flex;align-items:center;justify-content:space-between;gap:.6rem;flex-wrap:wrap;">
      <label class="switch">
        <input
          type="checkbox"
          checked={popVocode}
          onchange={(e) => {
            applyTokenEdit(popIdx, popSemi === 0 ? '' : popSemi > 0 ? `+${popSemi}` : `${popSemi}`, e.currentTarget.checked);
          }}
        />
        <span class="track"></span>
        vocode this word
      </label>
      <button
        type="button"
        class="linkish"
        onclick={() => {
          applyTokenEdit(popIdx, '', false);
          popIdx = -1;
        }}
      >
        clear word fx
      </button>
    </div>
  </div>
{/if}

<style>
  main {
    width: min(780px, 100% - 2rem);
    margin: clamp(1.25rem, 5vh, 2.8rem) auto 3rem;
    display: flex; flex-direction: column; gap: 1rem;
  }

  .mode-badge {
    display: inline-flex; align-items: center; gap: .35rem;
    font-size: .7rem; padding: .24rem .6rem; border-radius: 999px;
    border: 1px solid var(--line-2); background: var(--raised); color: var(--muted); white-space: nowrap;
  }
  .mode-badge.trained { color: var(--green); border-color: #1d4d39; background: #0e1f18; }
  .mode-badge.zeroshot { color: var(--blue); border-color: #164560; background: #0b2230; }
  .mode-badge i { width: 6px; height: 6px; border-radius: 50%; background: currentColor; display: inline-block; }

  .unavailable-banner {
    padding: .85rem 1rem; border-color: #5a4210; background: #1d1709;
    display: flex; flex-direction: column; gap: .25rem; font-size: .78rem; color: var(--amber);
  }
  .unavailable-banner b { color: var(--text); font-weight: 600; }

  .composer { padding: 1rem; }
  .voice-banner {
    display: flex; align-items: center; justify-content: space-between; gap: .6rem 1rem; flex-wrap: wrap;
    padding: .5rem .65rem; margin-bottom: .5rem; border-radius: 9px;
    background: rgba(255, 255, 255, .02); border: 1px solid var(--line);
    font-size: .73rem; color: var(--muted);
  }
  .voice-banner b { color: var(--text); font-weight: 500; }
  .cmd-copy {
    display: inline-flex; align-items: center; gap: .4rem;
    font-size: .7rem; padding: .2rem .55rem; border-radius: 6px;
    background: var(--surface); border: 1px solid var(--line-2); color: var(--yellow);
    cursor: pointer; max-width: 100%; overflow: hidden; text-overflow: ellipsis;
  }
  .cmd-copy:hover { border-color: var(--yellow); background: #1d1b0d; }

  .input-wrap { position: relative; }
  #text-input {
    display: block; width: 100%; background: transparent; border: none; resize: vertical;
    font-size: clamp(1.1rem, 3vw, 1.42rem); line-height: 1.48;
    padding: .5rem .35rem .3rem; min-height: 5.6rem; max-height: 45vh; caret-color: var(--yellow);
  }
  #text-input:focus-visible { outline: none; }
  #text-input::placeholder { color: #3e3e45; }

  .chips { display: flex; flex-wrap: wrap; gap: .3rem; padding: .35rem .35rem .65rem; min-height: 1.9rem; }
  .chip {
    display: inline-flex; align-items: center; gap: .28rem; cursor: pointer;
    font-size: .73rem; line-height: 1; padding: .3rem .52rem; border-radius: 999px;
    border: 1px solid var(--line-2); color: var(--text); background: var(--raised);
    transition: border-color .15s, transform .1s var(--ease); white-space: nowrap; user-select: none;
  }
  .chip:hover { border-color: #4f4f59; transform: translateY(-1px); }
  .chip.noise { color: var(--violet); border-color: #463763; background: #1a1526; cursor: default; }
  .chip.pause { color: var(--blue); border-color: #164560; background: #0b2230; cursor: default; }
  .chip.marked { border-color: rgba(255, 229, 0, .55); }
  .chip .note { color: var(--yellow); font-size: .66rem; }
  .chip .vo { color: var(--violet); font-size: .64rem; }

  .tone-row {
    display: flex; align-items: center; flex-wrap: wrap; gap: .38rem .5rem;
    padding: .55rem .35rem; border-top: 1px solid var(--line);
  }
  .tone-row .lbl { font-size: .7rem; letter-spacing: 1px; text-transform: uppercase; color: var(--dim); margin-right: .25rem; }
  .tone-list { display: flex; flex-wrap: wrap; gap: .35rem; }
  .tone-pill {
    cursor: pointer; background: var(--raised); border: 1px solid var(--line-2);
    border-radius: 999px; padding: .28rem .7rem; font-size: .74rem; color: var(--muted); transition: all .15s;
  }
  .tone-pill:hover { color: var(--text); border-color: #4a4a52; }
  .tone-pill.on { color: #000; background: var(--yellow); border-color: var(--yellow); font-weight: 500; }

  .bar {
    display: flex; align-items: center; justify-content: space-between; gap: .75rem; flex-wrap: wrap;
    border-top: 1px solid var(--line); padding-top: .75rem;
  }
  .bar .left { display: flex; align-items: center; gap: .55rem; flex-wrap: wrap; }
  .tweak[aria-expanded='true'] { color: #000; background: var(--yellow); border-color: var(--yellow); }
  .dot { width: 6px; height: 6px; border-radius: 50%; background: var(--amber); display: none; }
  .dot.shown { display: inline-block; }
  .tweak[aria-expanded='true'] .dot { background: #000; }
  .meter { color: var(--dim); font-size: .72rem; padding-left: .2rem; }
  .meter b { color: var(--muted); font-weight: 500; }
  .meter.warn, .meter.warn b { color: var(--amber); }

  .go {
    display: inline-flex; align-items: center; cursor: pointer;
    background: var(--yellow); color: #000; border: none; border-radius: 999px;
    font-family: Impact, 'Arial Black', sans-serif; font-size: 1.1rem; letter-spacing: 1.5px;
    padding: .6rem 1.45rem .55rem;
    box-shadow: 0 6px 20px rgba(255, 229, 0, .18);
    transition: transform .12s var(--ease), background .15s, box-shadow .15s, opacity .15s;
  }
  .go:hover:not(:disabled) { background: var(--yellow-2); box-shadow: 0 8px 26px rgba(255, 229, 0, .28); }
  .go:disabled { opacity: .35; cursor: not-allowed; box-shadow: none; transform: none; }

  .tweaks { display: grid; grid-template-rows: 0fr; transition: grid-template-rows .28s var(--ease); }
  .tweaks.open { grid-template-rows: 1fr; }
  .tweaks > .inner { overflow: hidden; min-height: 0; }
  .tweaks .body { padding: 1rem .35rem .25rem; display: flex; flex-direction: column; gap: 1rem; }
  .presets { display: flex; flex-wrap: wrap; gap: .35rem; }
  .presets button {
    cursor: pointer; background: var(--raised); border: 1px solid var(--line-2); border-radius: 999px;
    padding: .3rem .72rem; font-size: .74rem; color: var(--muted); transition: all .15s;
  }
  .presets button.on { color: #000; background: var(--yellow); border-color: var(--yellow); }

  .sliders { display: grid; grid-template-columns: repeat(auto-fit, minmax(210px, 1fr)); gap: .9rem 1.4rem; }
  .slider { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: .35rem .5rem; align-items: center; }
  .slider .name { color: var(--muted); font-size: .75rem; white-space: nowrap; }
  .slider output { color: var(--text); font-size: .75rem; font-variant-numeric: tabular-nums; text-align: right; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .slider input { grid-column: 1 / -1; }

  .toggles-row { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: .6rem 1.2rem; }
  .toggles { display: flex; flex-wrap: wrap; gap: .6rem 1.4rem; align-items: center; }
  .seed-wrap { display: inline-flex; align-items: center; gap: .4rem; font-size: .75rem; color: var(--muted); }
  .seed-wrap input { width: 7.5rem; padding: .28rem .5rem; font-size: .76rem; }

  .sing-panel { border-top: 1px dashed var(--line); padding-top: .9rem; display: flex; flex-direction: column; gap: .9rem; }
  .sing-midi { display: flex; flex-wrap: wrap; align-items: center; gap: .5rem .75rem; color: var(--muted); font-size: .75rem; }
  .sing-midi label { display: inline-flex; align-items: center; gap: .5rem; }
  .drawer-foot {
    display: flex; justify-content: space-between; align-items: center; flex-wrap: wrap; gap: .5rem;
    border-top: 1px dashed var(--line); padding-top: .75rem; font-size: .72rem; color: var(--dim);
  }

  .helpers { display: flex; flex-wrap: wrap; align-items: center; gap: .35rem .5rem; padding: .75rem .35rem 0; color: var(--dim); font-size: .72rem; }
  .helpers button {
    cursor: pointer; background: none; border: 1px solid var(--line); border-radius: 6px;
    padding: .14rem .46rem; font-size: .72rem; color: var(--muted); transition: all .15s;
  }
  .helpers button:hover { color: var(--yellow); border-color: var(--yellow); }
  .helpers button.noise-tag { color: var(--violet); border-color: #3b2d54; }
  .helpers button.noise-tag:hover { color: #e2d4ff; border-color: var(--violet); background: #1a1526; }
  .noise-wrap { display: inline-flex; flex-wrap: wrap; align-items: center; gap: .32rem; }

  .progress { margin-top: .85rem; }
  .progress .track { height: 3px; background: var(--line); border-radius: 999px; overflow: hidden; }
  .progress-bar { height: 100%; width: 0; background: var(--yellow); border-radius: 999px; transition: width .25s var(--ease); }
  .progress.indeterminate .progress-bar { width: 30%; animation: slide 1.3s ease-in-out infinite; }
  @keyframes slide { from { transform: translateX(-100%); } to { transform: translateX(340%); } }
  .status-row { display: flex; align-items: center; justify-content: space-between; gap: .75rem; margin-top: .45rem; }
  .status { font-size: .76rem; color: var(--muted); min-height: 1.1em; }
  .status.error { color: var(--red); }
  .cancel-btn { padding: .2rem .65rem; font-size: .75rem; color: var(--red); border-color: rgba(239, 68, 68, .35); }

  .result { padding: .9rem 1rem; display: flex; flex-direction: column; gap: .75rem; animation: rise .32s var(--ease); }
  @keyframes rise { from { transform: translateY(8px); opacity: 0; } to { transform: none; opacity: 1; } }
  .player-deck {
    display: flex; align-items: center; gap: .8rem;
    background: #0f0f12; border: 1px solid var(--line); border-radius: 10px; padding: .65rem .8rem;
  }
  .play-btn {
    width: 2.5rem; height: 2.5rem; border-radius: 50%; flex: none;
    background: var(--yellow); color: #000; border: none; font-size: 1rem;
    display: inline-flex; align-items: center; justify-content: center; cursor: pointer;
    box-shadow: 0 4px 14px rgba(255, 229, 0, .2);
  }
  .play-btn:hover { background: var(--yellow-2); }
  .wave-wrap { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: .28rem; }
  canvas { width: 100%; height: 56px; display: block; cursor: pointer; border-radius: 6px; }
  .time-row { display: flex; justify-content: space-between; font-size: .7rem; color: var(--dim); font-variant-numeric: tabular-nums; }

  .words { display: flex; flex-wrap: wrap; gap: .3rem; padding: .15rem 0; }
  .word {
    display: inline-flex; align-items: center; gap: .25rem;
    font-size: .8rem; padding: .26rem .55rem; border-radius: 7px; cursor: pointer;
    border: 1px solid var(--line-2); background: var(--raised); color: var(--text);
  }
  .word:hover { transform: translateY(-1px); border-color: #4f4f59; }
  .word.now { background: var(--yellow); color: #000; border-color: var(--yellow); box-shadow: 0 0 0 3px rgba(255, 229, 0, .16); }

  .result-bar { display: flex; align-items: center; justify-content: space-between; gap: .6rem; flex-wrap: wrap; border-top: 1px solid var(--line); padding-top: .65rem; }
  .summary { color: var(--dim); font-size: .74rem; }
  .acts2 { display: flex; flex-wrap: wrap; gap: .4rem; }

  .word-pop {
    position: fixed; z-index: 80; width: min(21rem, calc(100vw - 1.5rem));
    background: var(--surface); border: 1px solid var(--line-2); border-radius: 10px;
    box-shadow: 0 14px 40px rgba(0, 0, 0, .6); padding: .8rem .9rem;
    display: flex; flex-direction: column; gap: .65rem;
  }
  .word-pop .head { display: flex; justify-content: space-between; align-items: center; font-size: .8rem; }
  .word-pop .head b { color: var(--yellow); }

  .history h3 { font-size: .7rem; letter-spacing: 1.5px; text-transform: uppercase; color: var(--dim); font-weight: 500; margin: .5rem .25rem; }
  .history-head { display: flex; align-items: center; gap: .75rem; margin-bottom: .35rem; }
  .history-head h3 { flex: 1; }
  .history-head input { max-width: 16rem; font-size: .78rem; padding: .3rem .6rem; }
  .history-list { display: flex; flex-direction: column; gap: .3rem; }
  .past {
    display: flex; align-items: center; gap: .65rem; width: 100%;
    border: 1px solid transparent; border-radius: 10px; padding: .5rem .7rem; color: var(--muted); transition: all .15s;
  }
  .past:hover { background: var(--surface); border-color: var(--line); color: var(--text); }
  .past .replay {
    display: flex; align-items: center; gap: .65rem; flex: 1; min-width: 0;
    background: none; border: none; padding: 0; text-align: left; color: inherit; cursor: pointer;
  }
  .past .play { color: var(--yellow); font-size: .8rem; }
  .past .said { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: .82rem; }
  .past .meta-tag { font-size: .68rem; color: var(--dim); border: 1px solid var(--line); border-radius: 999px; padding: .08rem .45rem; white-space: nowrap; }
  .past .use { padding: .16rem .52rem; font-size: .7rem; border-radius: 999px; }

  footer { text-align: center; color: #4a4a52; font-size: .72rem; padding: 0 1rem 2rem; line-height: 1.8; }
  @media (max-width: 640px) {
    .bar { flex-direction: column-reverse; align-items: stretch; }
    .go { justify-content: center; padding: .8rem; }
    .go :global(kbd) { display: none; }
  }
</style>
