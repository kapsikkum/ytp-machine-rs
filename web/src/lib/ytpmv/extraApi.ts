import { get } from 'svelte/store';
import { ApiError, NotImplementedError } from '#lib/api.ts';
import { auth } from '#lib/auth.ts';

const BASE = '/api';

export interface MidiNotesResponse {
  parts: Record<string, [number, number, number][]>;
  counts: Record<string, number>;
  sampled: boolean;
}

export interface SampleDescribe {
  text: string;
  take: number;
  takes: number;
  hit: string | null;
  corpus: string;
  source: string;
  f0: number | null;
  midi: number | null;
  note: string | null;
  voiced: number;
  stability: number | null;
  duration: number;
}

export interface KeyboardSegment {
  note: number;
  offset: number;
  duration: number;
}

export interface PreviewMixKeyboardInfo {
  from?: number;
  duration?: number;
  problems?: Array<string | { part?: string; name?: string; text?: string; error?: string }>;
  options?: Record<string, unknown>;
  parts?: { id: string; corpus: string; volume: number; pan: number }[];
  keyboard?: KeyboardSegment[];
}

export interface SampleRequestBody {
  text: string;
  take?: number;
  corpus?: string;
  hit?: string | null;
}

export interface PreviewMixKeyboardBody {
  midi_id: string;
  part_id: string;
  parts: Record<string, unknown>[];
  options: Record<string, unknown>;
  voice?: string;
  notes: number[];
  seconds?: number;
}

function postHeaders(): Record<string, string> {
  const headers: Record<string, string> = { 'Content-Type': 'application/json' };
  const csrf = get(auth).csrf;
  if (csrf) headers['X-CSRF-Token'] = csrf;
  return headers;
}

async function failFromResponse(res: Response): Promise<never> {
  const raw = await res.text().catch(() => '');
  let obj: { error?: string; message?: string; detail?: string | { message?: string } } = {};
  if (raw) {
    try {
      obj = JSON.parse(raw) as typeof obj;
    } catch {
      /* non-JSON response */
    }
  }
  const detailMsg = typeof obj.detail === 'string' ? obj.detail : obj.detail?.message;
  const msg = obj.message ?? detailMsg ?? (raw.trim() ? raw.trim().slice(0, 140) : `the server replied ${res.status}`);
  if (res.status === 501) throw new NotImplementedError(msg);
  throw new ApiError(res.status, obj.error ?? `http_${res.status}`, msg);
}

async function doFetch(url: string, init: RequestInit): Promise<Response> {
  let res: Response;
  try {
    res = await fetch(url, { ...init, credentials: 'include' });
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e;
    throw new ApiError(0, 'network', `could not reach the server (${e instanceof Error ? e.message : String(e)})`);
  }
  if (!res.ok) await failFromResponse(res);
  return res;
}

/** Fetch high-resolution MIDI notes for the visible timeline viewport. */
export async function fetchMidiNotes(
  midiId: string,
  start: number,
  end?: number,
  parts?: string[] | string,
  signal?: AbortSignal
): Promise<MidiNotesResponse> {
  const query = new URLSearchParams();
  query.set('start', String(Math.max(0, start)));
  if (end !== undefined && Number.isFinite(end)) query.set('end', String(end));
  const partStr = Array.isArray(parts) ? parts.join(',') : (parts ?? '');
  if (partStr) query.set('parts', partStr);
  const res = await doFetch(`${BASE}/ytpmv/midi/${encodeURIComponent(midiId)}/notes?${query.toString()}`, {
    method: 'GET',
    headers: { Accept: 'application/json' },
    signal
  });
  return (await res.json()) as MidiNotesResponse;
}

/** Fetch pitch stability, take count, and source metadata for a sample. */
export async function fetchSampleInfo(body: SampleRequestBody, signal?: AbortSignal): Promise<SampleDescribe> {
  const payload: Record<string, unknown> = { text: body.text };
  if (body.take !== undefined) payload.take = body.take;
  if (body.corpus) payload.corpus = body.corpus;
  if (body.hit) payload.hit = body.hit;
  const res = await doFetch(`${BASE}/ytpmv/sample`, {
    method: 'POST',
    headers: { ...postHeaders(), Accept: 'application/json' },
    body: JSON.stringify(payload),
    signal
  });
  return (await res.json()) as SampleDescribe;
}

/** Fetch an MP4 sample clip preview and return an object URL for `<video>`. */
export async function fetchSampleVideo(body: SampleRequestBody, signal?: AbortSignal): Promise<string> {
  const payload: Record<string, unknown> = { text: body.text };
  if (body.take !== undefined) payload.take = body.take;
  if (body.corpus) payload.corpus = body.corpus;
  if (body.hit) payload.hit = body.hit;
  const res = await doFetch(`${BASE}/ytpmv/sample/video`, {
    method: 'POST',
    headers: postHeaders(),
    body: JSON.stringify(payload),
    signal
  });
  const blob = await res.blob();
  return URL.createObjectURL(blob);
}

/** Request a pitched multi-note keyboard bank from `/api/ytpmv/preview-mix`. */
export async function fetchPreviewMixKeyboard(
  body: PreviewMixKeyboardBody,
  signal?: AbortSignal
): Promise<{ blob: Blob; info: PreviewMixKeyboardInfo }> {
  const res = await doFetch(`${BASE}/ytpmv/preview-mix`, {
    method: 'POST',
    headers: postHeaders(),
    body: JSON.stringify(body),
    signal
  });
  let info: PreviewMixKeyboardInfo = {};
  try {
    info = JSON.parse(res.headers.get('x-ytpmv-info') ?? '{}') as PreviewMixKeyboardInfo;
  } catch {
    /* header absent or invalid */
  }
  return { blob: await res.blob(), info };
}

/** Open a streaming raw-PCM mix preview from `/api/ytpmv/preview-stream`. */
export async function openPreviewStream(body: Record<string, unknown>, signal?: AbortSignal): Promise<Response> {
  let res: Response;
  try {
    res = await fetch(`${BASE}/ytpmv/preview-stream`, {
      method: 'POST',
      headers: postHeaders(),
      body: JSON.stringify(body),
      credentials: 'same-origin',
      signal
    });
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e;
    throw new ApiError(0, 'network', `could not reach the server (${e instanceof Error ? e.message : String(e)})`);
  }
  if (!res.ok) await failFromResponse(res);
  return res;
}

