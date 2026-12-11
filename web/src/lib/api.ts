import type {
  AuditEntry,
  AuthStateResponse,
  BotsResponse,
  Corpus,
  CorpusClip,
  CorpusDiagnostics,
  CorpusSource,
  CorpusWaveform,
  EncoderReport,
  JobRecord,
  LoginResponse,
  MediaAsset,
  MediaListWithUsage,
  MidiAnalysis,
  MidiEntry,
  PartSettingsJson,
  Preset,
  Recommended,
  Role,
  Quota,
  Share,
  SpliceLookup,
  SpliceRecipe,
  SpliceRecipeGroup,
  Token,
  User,
  YtpmvInfo
} from './types';
import type { Project, ProjectMeta, StoredProject, TrackMix } from './project';

const BASE = '/api';

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
  }
}

/** The server answered 501: the endpoint is part of a later phase. */
export class NotImplementedError extends ApiError {
  constructor(message = 'not available yet') {
    super(501, 'not_implemented', message);
    this.name = 'NotImplementedError';
  }
}

export const NOT_AVAILABLE = 'not available yet';

/** Human text for any thrown thing; 501 always reads "not available yet". */
export function errorText(e: unknown): string {
  if (e instanceof NotImplementedError) return NOT_AVAILABLE;
  if (e instanceof ApiError) return e.message || e.code;
  if (e instanceof Error) return e.message;
  return String(e);
}

let csrfToken: string | null = null;
let unauthorizedHandler: (() => void) | null = null;

export function setCsrf(token: string | null): void {
  csrfToken = token;
}

/** Called when a non-auth request comes back 401 (session expired). */
export function onUnauthorized(handler: (() => void) | null): void {
  unauthorizedHandler = handler;
}

type Query = Record<string, string | number | undefined | null>;

interface RequestOptions {
  method?: string;
  body?: unknown;
  form?: FormData;
  query?: Query;
  signal?: AbortSignal;
}

function url(path: string, query?: Query): string {
  let u = BASE + path;
  if (query) {
    const p = new URLSearchParams();
    for (const [k, v] of Object.entries(query)) if (v !== undefined && v !== null && v !== '') p.set(k, String(v));
    const s = p.toString();
    if (s) u += '?' + s;
  }
  return u;
}

async function requestWithResponse<T>(path: string, opts: RequestOptions = {}): Promise<{ data: T; res: Response }> {
  const method = opts.method ?? 'GET';
  const headers: Record<string, string> = { Accept: 'application/json' };
  let body: BodyInit | undefined;
  if (opts.form) {
    body = opts.form;
  } else if (opts.body !== undefined) {
    headers['Content-Type'] = 'application/json';
    body = JSON.stringify(opts.body);
  }
  if (method !== 'GET' && method !== 'HEAD' && csrfToken) headers['X-CSRF-Token'] = csrfToken;

  let res: Response;
  try {
    res = await fetch(url(path, opts.query), { method, headers, body, credentials: 'include', signal: opts.signal });
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e;
    throw new ApiError(0, 'network', `could not reach the server (${e instanceof Error ? e.message : String(e)})`);
  }

  if (res.status === 204) return { data: undefined as T, res };

  const raw = await res.text();
  let data: unknown = undefined;
  if (raw) {
    try {
      data = JSON.parse(raw);
    } catch {
      data = undefined;
    }
  }

  if (!res.ok) {
    const obj = (data ?? {}) as { error?: string; message?: string };
    if (res.status === 501) throw new NotImplementedError(obj.message);
    if (res.status === 401 && !path.startsWith('/auth/')) unauthorizedHandler?.();
    const fallback = raw.trim() ? raw.trim().slice(0, 120) : res.statusText;
    throw new ApiError(res.status, obj.error ?? `http_${res.status}`, obj.message ?? `the server replied ${res.status} — ${fallback}`);
  }
  if (data === undefined && raw) throw new ApiError(res.status, 'bad_response', "the server replied with something that isn't JSON");
  return { data: data as T, res };
}

async function request<T>(path: string, opts: RequestOptions = {}): Promise<T> {
  return (await requestWithResponse<T>(path, opts)).data;
}

function headerBytes(res: Response, name: string): number | null {
  const v = res.headers.get(name);
  if (v === null) return null;
  const n = Number(v);
  return Number.isFinite(n) && n >= 0 ? n : null;
}

/** POST JSON, get a WAV back, with what the server did in `X-Ytpmv-Info`. */
async function audio(path: string, body: unknown, signal?: AbortSignal): Promise<{ blob: Blob; info: YtpmvInfo }> {
  const headers: Record<string, string> = { 'Content-Type': 'application/json' };
  if (csrfToken) headers['X-CSRF-Token'] = csrfToken;
  let res: Response;
  try {
    res = await fetch(url(path), { method: 'POST', headers, body: JSON.stringify(body), credentials: 'include', signal });
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e;
    throw new ApiError(0, 'network', `could not reach the server (${e instanceof Error ? e.message : String(e)})`);
  }
  if (!res.ok) {
    let obj: { error?: string; message?: string } = {};
    try {
      obj = (await res.json()) as typeof obj;
    } catch {
      /* not JSON */
    }
    if (res.status === 401) unauthorizedHandler?.();
    throw new ApiError(res.status, obj.error ?? `http_${res.status}`, obj.message ?? `the server replied ${res.status}`);
  }
  let info: YtpmvInfo = {};
  try {
    info = JSON.parse(res.headers.get('x-ytpmv-info') ?? '{}') as YtpmvInfo;
  } catch {
    /* no info */
  }
  return { blob: await res.blob(), info };
}

/** POST JSON, get a video back (the preview of a window), with what the server did in X-Preview-Info. */
async function video(path: string, body: unknown, signal?: AbortSignal): Promise<{ blob: Blob; info: PreviewInfo }> {
  const headers: Record<string, string> = { 'Content-Type': 'application/json' };
  if (csrfToken) headers['X-CSRF-Token'] = csrfToken;
  let res: Response;
  try {
    res = await fetch(url(path), { method: 'POST', headers, body: JSON.stringify(body), credentials: 'include', signal });
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e;
    throw new ApiError(0, 'network', `could not reach the server (${e instanceof Error ? e.message : String(e)})`);
  }
  if (!res.ok) {
    let obj: { error?: string; message?: string } = {};
    try {
      obj = (await res.json()) as typeof obj;
    } catch {
      /* not JSON */
    }
    if (res.status === 401) unauthorizedHandler?.();
    throw new ApiError(res.status, obj.error ?? `http_${res.status}`, obj.message ?? `the server replied ${res.status}`);
  }
  let info: PreviewInfo = { cache: res.headers.get('x-preview-cache') ?? '', ms: Number(res.headers.get('x-preview-ms') ?? 0) };
  try {
    info = { ...info, ...(JSON.parse(res.headers.get('x-preview-info') ?? '{}') as object) };
  } catch {
    /* no info */
  }
  return { blob: await res.blob(), info };
}

export interface PreviewInfo {
  /** hit when the window came from the server's cache. */
  cache: string;
  /** Milliseconds the server took. */
  ms: number;
  kind?: string;
  clips?: number;
  proxied?: number;
}

export interface PreviewRequest {
  project_id?: number;
  project?: Project;
  start: number;
  duration: number;
  tracks?: Partial<TrackMix>[];
}

export interface SpectrogramData {
  values: number[][];
  max_hz: number;
  bins: number;
  db_min: number;
  db_max: number;
}

export interface RichCorpusWaveform extends CorpusWaveform {
  end?: number;
  peak?: number;
  values?: number[];
  spectrogram?: SpectrogramData;
}

export interface ClipRating {
  word: string;
  score: number;
}

export interface RichCorpusClip extends CorpusClip {
  ratings?: ClipRating[];
  flags?: string[];
  aligned?: boolean;
  gap_after?: number | null;
}

export interface ClipLocation {
  id: number;
  source_id: number;
  word: string;
  start_time: number;
  end_time: number;
  source_file: string;
  kind: 'word' | 'noise';
}

export interface NegativeMargin {
  id: number;
  source_id: number;
  word: string;
  start_time: number;
  end_time: number;
  next_start?: number | null;
  margin: number;
  reason: string;
}

export interface LowConfidenceClip {
  id: number;
  source_id: number;
  word: string;
  start_time: number;
  end_time: number;
  reason: string;
}

export interface DownvotedClip {
  clip_id: number;
  source_id?: number | null;
  clip_word?: string | null;
  target_word: string;
  score: number;
}

export interface RichCorpusDiagnostics extends CorpusDiagnostics {
  out_of_range?: number;
  unindexed_downloads?: string[];
  negative_margins?: NegativeMargin[];
  low_confidence_clips?: LowConfidenceClip[];
  words_missing_pronunciations?: string[];
  downvoted_clips?: DownvotedClip[];
  aligned_clips?: number;
  alignment_coverage?: number;
  corpus_gop?: number;
  schema_version?: number;
}

export interface SuggestResponse {
  continuations: { word: string; sources: number }[];
  matched_len?: number;
  words: { word: string; clips: number }[];
}

export interface WordClipChoice {
  id: number;
  source_id: number;
  source: string;
  start: number;
  end: number;
  clean?: boolean;
  score?: number;
  reports?: number;
  vetoed?: boolean;
}

export interface ClipsForWordResponse {
  corpus: string;
  clips: WordClipChoice[];
}

export interface RateClipResponse {
  status?: string;
  word: string;
  scores: Record<string, number>;
  weights?: Record<string, number>;
}

export interface ReportBoundaryResponse {
  status?: string;
  reports?: Record<string, number> | number;
  total?: number;
}

export interface CorpusSettings {
  splice_mode?: 'strict' | 'loose' | 'desperate';
  mode?: 'strict' | 'loose' | 'desperate';
  max_units?: number;
  units?: number;
  min?: number;
  max?: number;
  default?: number;
}

export type SetClipRatingResponse =
  | { id?: number; ratings?: ClipRating[] | Record<string, number> }
  | ClipRating[];

export interface PronunciationTryResponse {
  word: string;
  phones: string[] | null;
  stored: string;
  guessed: boolean;
}

export interface PronunciationSaveResponse {
  word: string;
  phones: string[] | null;
  stored: string;
  scope: 'all' | 'voice';
}

export interface PronunciationDeleteResponse {
  word: string;
}

export interface SpliceSourceClip {
  id: number | null;
  source_id?: number;
  start_time?: number;
  end_time?: number;
  duration: number | null;
  ratings?: Record<string, number> | ClipRating[];
}

export interface SpliceSourceItem {
  word: string;
  pos?: number;
  phones: string[];
  clips: number;
  cuts: number;
  after_vowel?: boolean;
  function_word?: boolean;
  longest: number;
  clip_list?: SpliceSourceClip[];
  clip_indices?: number[];
}

export interface SpliceSourcesResponse {
  phones: string[];
  sources: SpliceSourceItem[];
}

export interface RichSpliceLookup extends SpliceLookup {
  known?: boolean;
  pron?: { scope: 'all' | 'voice'; value: string } | null;
  exact?: SpliceSourceClip[];
  exact_total?: number;
}

export interface SplicePieceRequest {
  phones: string[];
  source: string;
  clip_id?: number | null;
  start?: number | null;
  end?: number | null;
  render?: boolean;
}

export interface SplicePieceResponse {
  url?: string;
  from?: string;
  source_id: number;
  clip_id: number;
  start: number;
  end: number;
  src_start: number;
  src_end: number;
  fell_back?: boolean;
  duration?: number;
}

export interface SplicePreviewUnit {
  from: string;
  clip_id: number;
  phones: string[];
  fell_back?: boolean;
  duration: number;
  source_id?: number;
  start?: number;
  end?: number;
  src_start?: number;
  src_end?: number;
}

export type SplicePreviewMediaResult =
  | { kind: 'json'; url?: string; units: SplicePreviewUnit[] }
  | { kind: 'video' | 'audio'; blob: Blob; fellBack?: boolean; units?: SplicePreviewUnit[] };

export interface SynthTone {
  id: string;
  label: string;
  clips?: number;
}

export interface SynthVoiceManifest {
  rank?: number;
  utterances?: number;
  hours?: number;
  [k: string]: unknown;
}

export interface SynthInfoResponse {
  corpus?: string;
  corpus_name?: string;
  trained: boolean;
  mode?: 'fine-tuned' | 'zero-shot';
  available?: boolean;
  reason?: string;
  voice?: SynthVoiceManifest | null;
  tones?: SynthTone[];
  noises?: Record<string, number>;
  builtin_tags?: string[];
  train_command?: string;
}

export interface SynthWordSpan {
  i?: number;
  word: string;
  start: number;
  end: number;
}

export interface SynthResult {
  audio_url?: string;
  wav_url?: string;
  mp3_url?: string | null;
  duration?: number;
  sample_rate?: number;
  words?: SynthWordSpan[];
  waveform?: number[];
  corpus?: string;
  corpus_name?: string;
  mode?: string;
  tone_used?: string;
  seed?: string;
  took?: number;
}

export interface SynthGenerateResponse extends Partial<SynthResult> {
  job_id?: string;
  id?: string;
}

export interface SourceAlignStatus {
  available: boolean;
  reason?: string;
  pending: number;
  stale?: number;
  no_pronunciation: number;
  unknown_words: string[];
  corpus?: string;
  running: boolean;
  done?: number;
  total?: number;
  result?: { aligned: number; no_pronunciation: number; failed: number } | null;
  error?: string | null;
}

export interface SourceAlignTriggerResponse {
  started: boolean;
  source_id: number;
  corpus?: string;
}

export interface AdminSettings {
  encoder?: string;
  encode_workers?: number;
  workers?: number;
  available_encoders?: Record<string, boolean> | string[];
  clip_cache_mb?: number;
  clip_cache_max_mb?: number;
}

export interface QueueStatus {
  queued: number;
  running: number;
  completed?: number;
  workers?: number;
  [k: string]: unknown;
}

const json = (method: string, body?: unknown) => ({ method, body });
const enc = encodeURIComponent;

async function postSplicePreviewMedia(
  name: string,
  body: Record<string, unknown>,
  signal?: AbortSignal
): Promise<SplicePreviewMediaResult> {
  const headers: Record<string, string> = { 'Content-Type': 'application/json' };
  if (csrfToken) headers['X-CSRF-Token'] = csrfToken;
  let res: Response;
  try {
    res = await fetch(url(`/corpora/${enc(name)}/splice/preview`), {
      method: 'POST',
      headers,
      body: JSON.stringify(body),
      credentials: 'include',
      signal
    });
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e;
    throw new ApiError(0, 'network', `could not reach the server (${e instanceof Error ? e.message : String(e)})`);
  }
  if (!res.ok) {
    let obj: { error?: string; message?: string; detail?: string } = {};
    try {
      obj = (await res.json()) as typeof obj;
    } catch {
      /* not JSON */
    }
    if (res.status === 401) unauthorizedHandler?.();
    throw new ApiError(res.status, obj.error ?? `http_${res.status}`, obj.message ?? obj.detail ?? `the server replied ${res.status}`);
  }
  const ct = (res.headers.get('content-type') ?? '').toLowerCase();
  if (ct.includes('application/json')) {
    const data = (await res.json()) as { url?: string; units?: SplicePreviewUnit[] };
    return { kind: 'json', url: data.url, units: data.units ?? [] };
  }
  let units: SplicePreviewUnit[] | undefined;
  try {
    const rawUnits = res.headers.get('x-splice-units');
    if (rawUnits) units = JSON.parse(rawUnits) as SplicePreviewUnit[];
  } catch {
    /* ignore */
  }
  const fellBackHeader = res.headers.get('x-splice-fell-back');
  const fellBack = fellBackHeader === '1' || fellBackHeader === 'true';
  return {
    kind: ct.includes('video/') ? 'video' : 'audio',
    blob: await res.blob(),
    fellBack,
    units
  };
}

export const api = {
  health: () => request<{ ok: true; version: string }>('/health'),

  auth: {
    state: () => request<AuthStateResponse>('/auth/state'),
    setup: (token: string, username: string, password: string) =>
      request<{ user: User }>('/auth/setup', json('POST', { token, username, password })),
    login: (username: string, password: string) =>
      request<LoginResponse>('/auth/login', json('POST', { username, password })),
    logout: () => request<void>('/auth/logout', json('POST')),
    password: (current: string, next: string) =>
      request<void>('/auth/password', json('POST', { current, new: next }))
  },

  admin: {
    users: {
      list: () => request<User[]>('/admin/users'),
      create: (b: { username: string; password: string; roles: string[] }) =>
        request<User>('/admin/users', json('POST', b)),
      update: (id: number, b: { roles?: string[]; disabled?: boolean; password?: string }) =>
        request<User>(`/admin/users/${id}`, json('PATCH', b)),
      remove: (id: number) => request<void>(`/admin/users/${id}`, json('DELETE'))
    },
    roles: {
      list: () => request<Role[]>('/admin/roles'),
      create: (b: { name: string; permissions: string[]; quota?: Partial<Quota> }) =>
        request<Role>('/admin/roles', json('POST', b)),
      update: (name: string, b: { permissions?: string[]; quota?: Partial<Quota> }) =>
        request<Role>(`/admin/roles/${enc(name)}`, json('PATCH', b)),
      remove: (name: string) => request<void>(`/admin/roles/${enc(name)}`, json('DELETE'))
    },
    audit: (q: { limit?: number; before?: number } = {}) =>
      request<AuditEntry[]>('/admin/audit', { query: { limit: q.limit, before: q.before } }),
    encoders: () => request<EncoderReport>('/admin/encoders'),
    bots: () => request<BotsResponse>('/admin/bots'),
    saveBotsConfig: (body: Record<string, unknown>) => request<BotsResponse>('/admin/bots/config', json('PUT', body)),
    botAction: (platform: 'matrix' | 'discord', action: 'start' | 'stop' | 'restart') =>
      request<BotsResponse>(`/admin/bots/${enc(platform)}/${action}`, { method: 'POST' }),
    ensureBotUser: () => request<BotsResponse>('/admin/bots/service-user', { method: 'POST' }),
    settings: () => request<AdminSettings>('/admin/settings'),
    updateSettings: (body: { encoder?: string; encode_workers?: number; clip_cache_mb?: number }) =>
      request<AdminSettings>('/admin/settings', json('PATCH', body))
  },

  tokens: {
    list: () => request<Token[]>('/tokens'),
    create: (b: { name: string; permissions: string[]; expires_days?: number }) =>
      request<{ token: Token; secret: string }>('/tokens', json('POST', b)),
    remove: (id: number) => request<void>(`/tokens/${id}`, json('DELETE'))
  },

  corpora: {
    list: () => request<Corpus[]>('/corpora'),
    install: (file: File, opts?: { name?: string; replace?: boolean }) => {
      const form = new FormData();
      form.append('file', file);
      if (opts?.name?.trim()) form.append('name', opts.name.trim());
      if (opts?.replace !== undefined) form.append('replace', opts.replace ? 'true' : 'false');
      return request<Corpus>('/corpora/install', { method: 'POST', form });
    },
    remove: (name: string) => request<void>(`/corpora/${enc(name)}`, json('DELETE')),
    exportUrl: (name: string) => `${BASE}/corpora/${enc(name)}/export`,
    sources: (name: string) => request<CorpusSource[]>(`/corpora/${enc(name)}/sources`),
    clips: (
      name: string,
      q?: { source_id?: number; q?: string; kind?: 'word' | 'noise' | 'all'; limit?: number; offset?: number }
    ) => request<RichCorpusClip[]>(`/corpora/${enc(name)}/clips`, { query: q }),
    locateClip: (name: string, id: number) => request<ClipLocation>(`/corpora/${enc(name)}/clips/${id}/locate`),
    mediaUrl: (name: string, sourceId: number) => `${BASE}/corpora/${enc(name)}/media/${sourceId}`,
    waveform: (
      name: string,
      q: { source_id: number; start?: number; duration?: number; buckets?: number; spectrogram?: boolean },
      signal?: AbortSignal
    ) =>
      request<RichCorpusWaveform>(`/corpora/${enc(name)}/waveform`, {
        query: {
          source_id: q.source_id,
          start: q.start,
          duration: q.duration,
          buckets: q.buckets,
          spectrogram: q.spectrogram ? 'true' : undefined
        },
        signal
      }),
    addClip: (
      name: string,
      b: { source_id: number; kind?: 'word' | 'noise'; word: string; start_time: number; end_time: number }
    ) => request<RichCorpusClip>(`/corpora/${enc(name)}/clips`, json('POST', b)),
    updateClip: (
      name: string,
      id: number,
      b: { kind?: 'word' | 'noise'; word: string; start_time: number; end_time: number }
    ) => request<RichCorpusClip>(`/corpora/${enc(name)}/clips/${id}`, json('PATCH', b)),
    deleteClip: (name: string, id: number, kind: 'word' | 'noise' = 'word') =>
      request<void>(`/corpora/${enc(name)}/clips/${id}`, { method: 'DELETE', query: { kind } }),
    setClipRating: (name: string, id: number, word: string, rating: number) =>
      request<SetClipRatingResponse>(`/corpora/${enc(name)}/clips/${id}/rating`, json('PUT', { word, score: rating })),
    diagnostics: (name: string) => request<RichCorpusDiagnostics>(`/corpora/${enc(name)}/diagnostics`),
    words: (name: string) => request<{ words: Record<string, number> }>(`/corpora/${enc(name)}/words`),
    noises: (name: string) => request<{ noises: Record<string, number> }>(`/corpora/${enc(name)}/noises`),
    suggest: (name: string, context: string, prefix: string, limit = 10, signal?: AbortSignal) =>
      request<SuggestResponse>(`/corpora/${enc(name)}/suggest`, { query: { context, prefix, limit }, signal }),
    clipsForWord: (name: string, word: string, signal?: AbortSignal) =>
      request<ClipsForWordResponse>(`/corpora/${enc(name)}/clips-for/${enc(word)}`, { signal }),
    rateClip: (name: string, word: string, clipIds: number[], rating: number) =>
      request<RateClipResponse>(`/corpora/${enc(name)}/rate`, json('POST', { word, clips: clipIds, rating })),
    reportBoundary: (name: string, clipId: number, fault: string, word?: string) =>
      request<ReportBoundaryResponse>(
        `/corpora/${enc(name)}/boundary`,
        json('POST', { clip_id: clipId, clips: [clipId], kind: fault, fault, word })
      ),
    settings: (name: string) => request<CorpusSettings>(`/corpora/${enc(name)}/settings`),
    saveSettings: (name: string, settings: { splice_mode?: string; max_units?: number }) =>
      request<CorpusSettings>(`/corpora/${enc(name)}/settings`, json('POST', settings)),
    pronunciationTry: (name: string, word: string, value: string, signal?: AbortSignal) =>
      request<PronunciationTryResponse>(`/corpora/${enc(name)}/pronunciations/${enc(word)}/try`, {
        ...json('POST', { value }),
        signal
      }),
    pronunciationSave: (name: string, word: string, value: string, scope: 'all' | 'voice' = 'all') =>
      request<PronunciationSaveResponse>(`/corpora/${enc(name)}/pronunciations/${enc(word)}`, json('PUT', { value, scope })),
    pronunciationDelete: (name: string, word: string, scope: 'all' | 'voice' = 'all') =>
      request<PronunciationDeleteResponse>(`/corpora/${enc(name)}/pronunciations/${enc(word)}`, {
        method: 'DELETE',
        query: { scope }
      }),
    sourceAlignStatus: (name: string, sourceId: number, signal?: AbortSignal) =>
      request<SourceAlignStatus>(`/corpora/${enc(name)}/sources/${sourceId}/align`, { signal }),
    sourceAlignTrigger: (name: string, sourceId: number, redo = false) =>
      request<SourceAlignTriggerResponse>(`/corpora/${enc(name)}/sources/${sourceId}/align`, {
        method: 'POST',
        query: { redo: redo ? 'true' : undefined }
      }),
    spliceLookup: (name: string, word: string, mode: 'strict' | 'loose' | 'desperate' = 'strict') =>
      request<RichSpliceLookup>(`/corpora/${enc(name)}/splice/lookup`, { query: { word, mode } }),
    spliceSources: (name: string, phones: string[], limit = 30, signal?: AbortSignal) =>
      request<SpliceSourcesResponse>(`/corpora/${enc(name)}/splice/sources`, {
        query: { phones: phones.join(','), limit },
        signal
      }),
    splicePiece: (name: string, body: SplicePieceRequest, signal?: AbortSignal) =>
      request<SplicePieceResponse>(`/corpora/${enc(name)}/splice/piece`, { ...json('POST', body), signal }),
    recipes: (name: string) => request<SpliceRecipe[]>(`/corpora/${enc(name)}/splice/recipes`),
    saveRecipe: (name: string, word: string, groups: SpliceRecipeGroup[]) =>
      request<SpliceRecipe>(`/corpora/${enc(name)}/splice/recipes/${enc(word)}`, json('POST', { groups })),
    deleteRecipe: (name: string, word: string) =>
      request<void>(`/corpora/${enc(name)}/splice/recipes/${enc(word)}`, json('DELETE')),
    splicePreview: (name: string, segments: { clip_id: number; start: number; end: number }[], signal?: AbortSignal) =>
      audio(`/corpora/${enc(name)}/splice/preview`, { segments }, signal).then((r) => r.blob),
    splicePreviewMedia: (name: string, body: Record<string, unknown>, signal?: AbortSignal) =>
      postSplicePreviewMedia(name, body, signal)
  },

  synth: {
    info: (voice?: string, signal?: AbortSignal) =>
      request<SynthInfoResponse>('/synth/info', { query: { voice }, signal }),
    generate: (body: { text: string; options?: Record<string, unknown>; voice?: string; corpus?: string }) =>
      request<SynthGenerateResponse>('/synth/generate', json('POST', body))
  },

  media: {
    list: () => request<MediaAsset[]>('/media'),
    listWithUsage: async (): Promise<MediaListWithUsage> => {
      const { data, res } = await requestWithResponse<MediaAsset[]>('/media');
      return {
        assets: data,
        used_bytes: headerBytes(res, 'x-media-used-bytes'),
        quota_bytes: headerBytes(res, 'x-media-quota-bytes')
      };
    },
    thumbUrl: (id: string) => `${BASE}/media/${enc(id)}/thumb`,
    upload: (file: File, name?: string) => {
      const form = new FormData();
      form.append('file', file);
      if (name?.trim()) form.append('name', name.trim());
      return request<MediaAsset>('/media', { method: 'POST', form });
    },
    fromJob: (jobId: string, name?: string) =>
      request<MediaAsset>(`/media/from-job/${enc(jobId)}`, json('POST', name ? { name } : {})),
    remove: (id: string) => request<void>(`/media/${enc(id)}`, json('DELETE'))
  },

  ytp: {
    generate: (body: Record<string, unknown>) => request<{ job_id: string }>('/ytp/generate', json('POST', body)),
    /** The plan of a sentence as a project, not rendered; with save, stored and { id } answered. */
    plan: (body: Record<string, unknown>) => request<{ id?: number; project?: Project }>('/ytp/plan', json('POST', body))
  },
  ytpmv: {
    library: () => request<MidiEntry[]>('/ytpmv/library'),
    upload: (file: File, voice?: string) => {
      const form = new FormData();
      form.append('midi', file);
      if (voice) form.append('voice', voice);
      return request<MidiAnalysis>('/ytpmv/midi', { method: 'POST', form });
    },
    open: (id: string, voice?: string) => request<MidiAnalysis>(`/ytpmv/midi/${enc(id)}`, { query: { voice } }),
    rename: (id: string, title: string) => request<{ midi_id: string; title: string }>(`/ytpmv/midi/${enc(id)}`, json('PATCH', { title })),
    remove: (id: string) => request<void>(`/ytpmv/midi/${enc(id)}`, json('DELETE')),
    part: (id: string, part: string, voice?: string) =>
      request<{ id: string; recommended: Recommended; settings: PartSettingsJson }>(`/ytpmv/midi/${enc(id)}/part/${enc(part)}`, {
        query: { voice }
      }),
    sampleAudio: (body: { text: string; take?: number; corpus?: string; hit?: string }, signal?: AbortSignal) =>
      audio('/ytpmv/sample/audio', body, signal),
    previewPart: (body: Record<string, unknown>, signal?: AbortSignal) => audio('/ytpmv/preview', body, signal),
    previewMix: (body: Record<string, unknown>, signal?: AbortSignal) => audio('/ytpmv/preview-mix', body, signal),
    render: (body: Record<string, unknown>) => request<{ job_id: string }>('/ytpmv/render', json('POST', body)),
    plan: (body: Record<string, unknown>) => request<{ id?: number; project?: Project }>('/ytpmv/plan', json('POST', body))
  },
  jobs: {
    get: (id: string) => request<JobRecord>(`/jobs/${enc(id)}`),
    /** Cancels an active job; deletes a finished one with its video. */
    cancel: (id: string) => request<void>(`/jobs/${enc(id)}`, json('DELETE')),
    resultUrl: (id: string) => `${BASE}/jobs/${enc(id)}/result`
  },
  encode: {
    /** Every preset an export may ask for; `allowed: false` marks an hq preset this caller cannot use. */
    presets: () => request<{ hq: boolean; presets: Preset[] }>('/encode/presets'),
    /** Re-encode a finished job with another preset; a new `encode` job starts. */
    export: (id: string, preset: string) => request<{ job_id: string }>(`/jobs/${enc(id)}/export`, json('POST', { preset }))
  },
  projects: {
    list: () => request<ProjectMeta[]>('/projects'),
    get: (id: number) => request<StoredProject>(`/projects/${id}`),
    create: (project: Project, name?: string) => request<StoredProject>('/projects', json('POST', { project, name })),
    update: (id: number, b: { project?: Project; name?: string; revision?: number }) =>
      request<StoredProject>(`/projects/${id}`, json('PATCH', b)),
    remove: (id: number) => request<void>(`/projects/${id}`, json('DELETE')),
    shares: (id: number) => request<Share[]>(`/projects/${id}/shares`),
    share: (id: number, b: { username: string; access: 'read' | 'write' }) =>
      request<Share[]>(`/projects/${id}/shares`, json('POST', b)),
    unshare: (id: number, username: string) => request<void>(`/projects/${id}/shares/${enc(username)}`, json('DELETE')),
    render: (id: number) => request<{ job_id: string }>(`/projects/${id}/render`, json('POST'))
  },
  /** A low-res render of a window of a project. */
  preview: (body: PreviewRequest, signal?: AbortSignal) => video('/preview', body, signal),

  // Top-level convenience aliases matching the Rust server endpoint contract
  words: (corpus: string) => request<{ words: Record<string, number> }>(`/corpora/${enc(corpus)}/words`),
  noises: (corpus: string) => request<{ noises: Record<string, number> }>(`/corpora/${enc(corpus)}/noises`),
  suggest: (corpus: string, context: string, prefix: string, limit = 10, signal?: AbortSignal) =>
    request<SuggestResponse>(`/corpora/${enc(corpus)}/suggest`, { query: { context, prefix, limit }, signal }),
  clipsForWord: (corpus: string, word: string, signal?: AbortSignal) =>
    request<ClipsForWordResponse>(`/corpora/${enc(corpus)}/clips-for/${enc(word)}`, { signal }),
  rateClip: (corpus: string, word: string, clipIds: number[], rating: number) =>
    request<RateClipResponse>(`/corpora/${enc(corpus)}/rate`, json('POST', { word, clips: clipIds, rating })),
  reportBoundary: (corpus: string, clipId: number, fault: string, word?: string) =>
    request<ReportBoundaryResponse>(
      `/corpora/${enc(corpus)}/boundary`,
      json('POST', { clip_id: clipId, clips: [clipId], kind: fault, fault, word })
    ),
  corpusSettings: (corpus: string) => request<CorpusSettings>(`/corpora/${enc(corpus)}/settings`),
  saveCorpusSettings: (corpus: string, settings: { splice_mode?: string; max_units?: number }) =>
    request<CorpusSettings>(`/corpora/${enc(corpus)}/settings`, json('POST', settings)),
  exportCorpusUrl: (corpus: string) => `${BASE}/corpora/${enc(corpus)}/export`,
  locateClip: (corpus: string, id: number) => request<ClipLocation>(`/corpora/${enc(corpus)}/clips/${id}/locate`),
  setClipRating: (corpus: string, id: number, word: string, rating: number) =>
    request<SetClipRatingResponse>(`/corpora/${enc(corpus)}/clips/${id}/rating`, json('PUT', { word, score: rating })),
  pronunciationTry: (corpus: string, word: string, value: string, signal?: AbortSignal) =>
    request<PronunciationTryResponse>(`/corpora/${enc(corpus)}/pronunciations/${enc(word)}/try`, {
      ...json('POST', { value }),
      signal
    }),
  pronunciationSave: (corpus: string, word: string, value: string, scope: 'all' | 'voice' = 'all') =>
    request<PronunciationSaveResponse>(`/corpora/${enc(corpus)}/pronunciations/${enc(word)}`, json('PUT', { value, scope })),
  pronunciationDelete: (corpus: string, word: string, scope: 'all' | 'voice' = 'all') =>
    request<PronunciationDeleteResponse>(`/corpora/${enc(corpus)}/pronunciations/${enc(word)}`, {
      method: 'DELETE',
      query: { scope }
    }),
  spliceSources: (corpus: string, phones: string[], limit = 30, signal?: AbortSignal) =>
    request<SpliceSourcesResponse>(`/corpora/${enc(corpus)}/splice/sources`, {
      query: { phones: phones.join(','), limit },
      signal
    }),
  splicePiece: (corpus: string, body: SplicePieceRequest, signal?: AbortSignal) =>
    request<SplicePieceResponse>(`/corpora/${enc(corpus)}/splice/piece`, { ...json('POST', body), signal }),
  synthInfo: (voice?: string, signal?: AbortSignal) =>
    request<SynthInfoResponse>('/synth/info', { query: { voice }, signal }),
  synthGenerate: (body: { text: string; options?: Record<string, unknown>; voice?: string; corpus?: string }) =>
    request<SynthGenerateResponse>('/synth/generate', json('POST', body)),
  sourceAlignStatus: (corpus: string, sourceId: number, signal?: AbortSignal) =>
    request<SourceAlignStatus>(`/corpora/${enc(corpus)}/sources/${sourceId}/align`, { signal }),
  sourceAlignTrigger: (corpus: string, sourceId: number, redo = false) =>
    request<SourceAlignTriggerResponse>(`/corpora/${enc(corpus)}/sources/${sourceId}/align`, {
      method: 'POST',
      query: { redo: redo ? 'true' : undefined }
    }),
  adminSettings: () => request<AdminSettings>('/admin/settings'),
  updateAdminSettings: (body: { encoder?: string; encode_workers?: number; clip_cache_mb?: number }) =>
    request<AdminSettings>('/admin/settings', json('PATCH', body)),
  reloadCaches: () => request<{ status?: string }>('/reload', json('POST')),
  queueStatus: () => request<QueueStatus>('/queue')
};
