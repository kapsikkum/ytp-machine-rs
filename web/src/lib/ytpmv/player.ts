// One active playback session for the whole page: starting something stops what was playing.

export interface PlayStreamOptions {
  onTime?: (seconds: number) => void;
  onFirstAudio?: () => void;
  onBuffering?: (buffering: boolean) => void;
  onDone?: () => void;
  abort?: AbortController;
}

type Mode = 'none' | 'element' | 'stream';

let mode: Mode = 'none';
let sessionId = 0;

// HTMLAudioElement state (single-clip / part / sample WAV playback)
let el: HTMLAudioElement | null = null;
let url: string | null = null;

// WebAudio stream state
let audioCtx: AudioContext | null = null;
let gainNode: GainNode | null = null;
let streamAbort: AbortController | null = null;
let streamReader: ReadableStreamDefaultReader<Uint8Array> | null = null;
const activeSources = new Set<AudioBufferSourceNode>();
let streamActive = false;
let streamPaused = false;
let streamStarted = false;
let streamEnded = false;
let streamDuration = 0;
let originCtxTime = 0;
let nextStartTime = 0;
let bufferedAudioSec = 0;
let stalledAtCtxTime: number | null = null;
let lastStreamTime = 0;
let isBuffering = false;

let timer: ReturnType<typeof setInterval> | undefined;
let onEnd: (() => void) | null = null;
let onTimeCb: ((seconds: number) => void) | null = null;
let onBufferingCb: ((buffering: boolean) => void) | null = null;

const VOLUME_KEY = 'ytp-ytpmv-volume';
const MUTED_KEY = 'ytp-ytpmv-muted';
const DEFAULT_VOLUME = 0.9;

function clampVolume(v: number): number {
  if (!Number.isFinite(v)) return DEFAULT_VOLUME;
  return Math.min(1.5, Math.max(0, v));
}

function readStoredVolume(): number {
  try {
    if (typeof localStorage === 'undefined') return DEFAULT_VOLUME;
    const raw = localStorage.getItem(VOLUME_KEY);
    if (raw === null) return DEFAULT_VOLUME;
    const n = Number.parseFloat(raw);
    return Number.isFinite(n) ? clampVolume(n) : DEFAULT_VOLUME;
  } catch {
    return DEFAULT_VOLUME;
  }
}

function readStoredMuted(): boolean {
  try {
    if (typeof localStorage === 'undefined') return false;
    const raw = localStorage.getItem(MUTED_KEY);
    return raw === 'true';
  } catch {
    return false;
  }
}

let volume = readStoredVolume();
let muted = readStoredMuted();

function getAudioContext(): AudioContext {
  if (!audioCtx) {
    try {
      audioCtx = new AudioContext({ sampleRate: 44100 });
    } catch {
      audioCtx = new AudioContext();
    }
  }
  return audioCtx;
}

function getGainNode(ctx: AudioContext): GainNode {
  if (!gainNode) {
    gainNode = ctx.createGain();
    gainNode.gain.value = muted ? 0 : volume;
    gainNode.connect(ctx.destination);
  }
  return gainNode;
}

function syncOutputLevels(): void {
  const effective = muted ? 0 : volume;
  if (gainNode) {
    if (audioCtx) {
      gainNode.gain.setValueAtTime(effective, audioCtx.currentTime);
    }
    gainNode.gain.value = effective;
  }
  if (el) {
    el.volume = Math.min(1, Math.max(0, volume));
    el.muted = muted;
  }
}

export function setVolume(v: number): void {
  volume = clampVolume(v);
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(VOLUME_KEY, String(volume));
    }
  } catch {
    /* ignore storage errors */
  }
  syncOutputLevels();
}

export function getVolume(): number {
  return volume;
}

export function setMuted(m: boolean): void {
  muted = Boolean(m);
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(MUTED_KEY, String(muted));
    }
  } catch {
    /* ignore storage errors */
  }
  syncOutputLevels();
}

export function isMuted(): boolean {
  return muted;
}

function parsePositiveInt(raw: string | null, fallback: number): number {
  if (!raw) return fallback;
  const n = Number.parseInt(raw, 10);
  return Number.isFinite(n) && n > 0 ? n : fallback;
}

function parseNonNegativeFloat(raw: string | null, fallback: number): number {
  if (!raw) return fallback;
  const n = Number.parseFloat(raw);
  return Number.isFinite(n) && n >= 0 ? n : fallback;
}

function setBuffering(next: boolean): void {
  if (isBuffering === next) return;
  isBuffering = next;
  onBufferingCb?.(next);
}

function computeStreamTime(): number {
  if (!audioCtx || !streamStarted) return 0;
  const raw = Math.max(0, Math.min(bufferedAudioSec, audioCtx.currentTime - originCtxTime));
  if (raw > lastStreamTime) lastStreamTime = raw;
  return lastStreamTime;
}

function stopTimer(): void {
  clearInterval(timer);
  timer = undefined;
}

function startTimer(): void {
  stopTimer();
  timer = setInterval(() => {
    if (mode === 'element') {
      if (el && !el.paused) onTimeCb?.(el.currentTime);
    } else if (mode === 'stream') {
      if (streamActive && !streamPaused && streamStarted && audioCtx) {
        if (audioCtx.currentTime >= nextStartTime && !streamEnded) {
          if (stalledAtCtxTime === null) {
            stalledAtCtxTime = nextStartTime;
          }
          setBuffering(true);
          lastStreamTime = Math.max(lastStreamTime, bufferedAudioSec);
          onTimeCb?.(bufferedAudioSec);
        } else {
          onTimeCb?.(computeStreamTime());
        }
      }
    }
  }, 50);
}

function release(): void {
  sessionId++;
  stopTimer();

  if (el) {
    el.onended = null;
    el.pause();
    el.removeAttribute('src');
    el.load();
  }
  if (url) URL.revokeObjectURL(url);
  url = null;

  if (streamAbort) {
    streamAbort.abort();
    streamAbort = null;
  }
  if (streamReader) {
    void streamReader.cancel().catch(() => {});
    streamReader = null;
  }
  for (const src of activeSources) {
    src.onended = null;
    try {
      src.stop();
    } catch {
      /* already stopped */
    }
    try {
      src.disconnect();
    } catch {
      /* already disconnected */
    }
  }
  activeSources.clear();
  streamActive = false;
  streamPaused = false;
  streamStarted = false;
  streamEnded = false;
  streamDuration = 0;
  originCtxTime = 0;
  nextStartTime = 0;
  bufferedAudioSec = 0;
  stalledAtCtxTime = null;
  lastStreamTime = 0;
  setBuffering(false);

  mode = 'none';
  onTimeCb = null;
  onBufferingCb = null;
  const done = onEnd;
  onEnd = null;
  done?.();
}

function checkStreamFinished(): void {
  if (mode === 'stream' && streamEnded && activeSources.size === 0) {
    release();
  }
}

/** Unlock/resume shared AudioContext synchronously on a user gesture before async stream setup. */
export function primeAudio(): void {
  const ctx = getAudioContext();
  getGainNode(ctx);
  syncOutputLevels();
  if (ctx.state === 'suspended') {
    void ctx.resume().catch(() => {});
  }
}

export function stop(): void {
  release();
}

export function pause(): void {
  stopTimer();
  if (mode === 'element') {
    el?.pause();
  } else if (mode === 'stream' && streamActive) {
    streamPaused = true;
    if (audioCtx && audioCtx.state === 'running') {
      void audioCtx.suspend().catch(() => {});
    }
  }
}

export async function resume(): Promise<void> {
  if (mode === 'element') {
    if (!el || !url) return;
    if (el.ended) el.currentTime = 0;
    syncOutputLevels();
    await el.play();
    startTimer();
  } else if (mode === 'stream') {
    if (!streamActive || !audioCtx) return;
    streamPaused = false;
    syncOutputLevels();
    await audioCtx.resume();
    startTimer();
  }
}

export function seekTo(seconds: number): boolean {
  if (mode !== 'element' || !el || !url || !Number.isFinite(el.duration)) return false;
  if (seconds < 0 || seconds > el.duration) return false;
  el.currentTime = seconds;
  return true;
}

export function isLoaded(): boolean {
  if (mode === 'element') return Boolean(el && url);
  if (mode === 'stream') return streamActive;
  return false;
}

export function isPaused(): boolean {
  if (mode === 'element') return !el || el.paused;
  if (mode === 'stream') return !streamActive || streamPaused;
  return true;
}

export function getDuration(): number {
  if (mode === 'element') return el && Number.isFinite(el.duration) ? el.duration : 0;
  if (mode === 'stream') return streamDuration;
  return 0;
}

export function getCurrentTime(): number {
  if (mode === 'element') return el ? el.currentTime : 0;
  if (mode === 'stream') {
    if (!audioCtx || !streamStarted) return 0;
    if (isBuffering) return bufferedAudioSec;
    return computeStreamTime();
  }
  return 0;
}

/** Play a WAV. `onTime` gets seconds into it as it plays; `done` fires once it ends or is replaced. */
export async function play(blob: Blob, onTime?: (seconds: number) => void, done?: () => void): Promise<void> {
  release();
  mode = 'element';
  el ??= new Audio();
  syncOutputLevels();
  url = URL.createObjectURL(blob);
  onEnd = done ?? null;
  onTimeCb = onTime ?? null;
  el.src = url;
  el.onended = () => release();
  try {
    await el.play();
  } catch (e) {
    release();
    throw e;
  }
  startTimer();
}

const INITIAL_CUSHION_SEC = 0.15;

/** Stream interleaved s16le PCM over HTTP with gapless WebAudio scheduling. */
export async function playStream(res: Response, opts: PlayStreamOptions = {}): Promise<void> {
  release();
  const mySession = sessionId;
  const abort = opts.abort ?? new AbortController();
  if (abort.signal.aborted) {
    throw new DOMException('Aborted', 'AbortError');
  }
  if (!res.body) {
    throw new Error('Preview stream response has no body');
  }

  const ctx = getAudioContext();
  const masterGain = getGainNode(ctx);
  syncOutputLevels();
  if (ctx.state === 'suspended') {
    await ctx.resume();
    if (mySession !== sessionId) return;
  }

  const sampleRate = parsePositiveInt(res.headers.get('x-sample-rate'), 44100);
  const channels = parsePositiveInt(res.headers.get('x-channels'), 2);
  const frameBytes = channels * 2;

  mode = 'stream';
  streamAbort = abort;
  streamActive = true;
  streamPaused = false;
  streamStarted = false;
  streamEnded = false;
  streamDuration = parseNonNegativeFloat(res.headers.get('x-stream-duration'), 0);
  originCtxTime = 0;
  nextStartTime = 0;
  bufferedAudioSec = 0;
  stalledAtCtxTime = null;
  lastStreamTime = 0;
  isBuffering = false;
  onTimeCb = opts.onTime ?? null;
  onBufferingCb = opts.onBuffering ?? null;
  onEnd = opts.onDone ?? null;

  const scheduleBuffer = (buf: AudioBuffer, at: number): void => {
    const src = ctx.createBufferSource();
    src.buffer = buf;
    src.connect(masterGain);
    activeSources.add(src);
    src.onended = () => {
      if (mySession !== sessionId) return;
      activeSources.delete(src);
      checkStreamFinished();
    };
    src.start(at);
  };

  let pendingBuffers: AudioBuffer[] = [];
  let pendingDuration = 0;

  const flushInitialBuffers = (): void => {
    if (streamStarted || pendingBuffers.length === 0) return;
    const startAt = ctx.currentTime + 0.04;
    originCtxTime = startAt;
    nextStartTime = startAt;
    for (const buf of pendingBuffers) {
      scheduleBuffer(buf, nextStartTime);
      nextStartTime += buf.duration;
      bufferedAudioSec += buf.duration;
    }
    pendingBuffers = [];
    pendingDuration = 0;
    streamStarted = true;
    setBuffering(false);
    startTimer();
    opts.onFirstAudio?.();
  };

  const reader = res.body.getReader();
  streamReader = reader;
  let leftover = new Uint8Array(0);

  try {
    while (true) {
      const { done, value } = await reader.read();
      if (mySession !== sessionId) return;
      if (done) break;
      if (!value || value.byteLength === 0) continue;

      let combined: Uint8Array;
      if (leftover.byteLength > 0) {
        combined = new Uint8Array(leftover.byteLength + value.byteLength);
        combined.set(leftover, 0);
        combined.set(value, leftover.byteLength);
      } else {
        combined = value;
      }

      const rem = combined.byteLength % frameBytes;
      const usableBytes = combined.byteLength - rem;
      leftover = rem > 0 ? combined.slice(usableBytes) : new Uint8Array(0);
      if (usableBytes === 0) continue;

      const frames = usableBytes / frameBytes;
      const buf = ctx.createBuffer(channels, frames, sampleRate);
      const view = new DataView(combined.buffer, combined.byteOffset, usableBytes);
      const chanData: Float32Array[] = [];
      for (let ch = 0; ch < channels; ch++) {
        chanData.push(buf.getChannelData(ch));
      }
      for (let i = 0; i < frames; i++) {
        const base = i * frameBytes;
        for (let ch = 0; ch < channels; ch++) {
          chanData[ch][i] = view.getInt16(base + ch * 2, true) / 32768;
        }
      }

      if (!streamStarted) {
        pendingBuffers.push(buf);
        pendingDuration += buf.duration;
        if (pendingDuration >= INITIAL_CUSHION_SEC) {
          flushInitialBuffers();
        }
      } else if (nextStartTime < ctx.currentTime) {
        if (stalledAtCtxTime === null) {
          stalledAtCtxTime = nextStartTime;
        }
        setBuffering(true);
        const resumeAt = Math.max(nextStartTime, ctx.currentTime + 0.03);
        originCtxTime += resumeAt - nextStartTime;
        scheduleBuffer(buf, resumeAt);
        nextStartTime = resumeAt + buf.duration;
        bufferedAudioSec += buf.duration;
        stalledAtCtxTime = null;
        setBuffering(false);
      } else {
        scheduleBuffer(buf, nextStartTime);
        nextStartTime += buf.duration;
        bufferedAudioSec += buf.duration;
        if (isBuffering) {
          stalledAtCtxTime = null;
          setBuffering(false);
        }
      }
    }

    if (mySession !== sessionId) return;
    if (!streamStarted && pendingBuffers.length > 0) {
      flushInitialBuffers();
    }
    streamEnded = true;
    streamReader = null;
    checkStreamFinished();
  } catch (e) {
    if (mySession !== sessionId) return;
    release();
    throw e;
  }
}
