use std::path::PathBuf;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Multipart, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;
use tower_http::services::ServeFile;
use ytp_core::{CorpusEvent, Error, Event};
use ytp_corpus::{slug_from_filename, ClipEntry, Corpus, Diagnostics, SourceSummary};
use ytp_media::proc::{self, RunError};

use crate::auth::{ClientIp, CurrentUser};
use crate::error::{ApiError, ApiJson, ApiPath, ApiQuery, ApiResult};
use crate::routes::MAX_BUNDLE_BYTES;
use crate::AppState;

pub async fn list(State(st): State<AppState>, _u: CurrentUser) -> ApiResult<Json<Vec<Corpus>>> {
    Ok(Json(st.corpora.list().await?))
}

/// Removes the spooled upload however the request ends.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Multipart: `file` (required, the `.tar.zst`), optional `name` (defaults to
/// the file name) and `replace` (`true` to overwrite an existing corpus).
pub async fn install(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    mut form: Multipart,
) -> ApiResult<Json<Corpus>> {
    let bad = |e: axum::extract::multipart::MultipartError| ApiError::bad_request(e.body_text());
    let tmp = TempFile(st.corpora.upload_path());
    let mut filename: Option<String> = None;
    let mut name: Option<String> = None;
    let mut replace = false;

    while let Some(mut field) = form.next_field().await.map_err(bad)? {
        match field.name() {
            Some("file") => {
                if filename.is_some() {
                    return Err(ApiError::bad_request("only one file per install"));
                }
                filename = Some(field.file_name().unwrap_or("corpus.tar.zst").to_string());
                let mut out = tokio::fs::File::create(&tmp.0).await.map_err(Error::from)?;
                let mut size = 0usize;
                while let Some(chunk) = field.chunk().await.map_err(bad)? {
                    size += chunk.len();
                    if size > MAX_BUNDLE_BYTES {
                        return Err(Error::TooLarge("bundle is over 8 GiB".into()).into());
                    }
                    out.write_all(&chunk).await.map_err(Error::from)?;
                }
                out.flush().await.map_err(Error::from)?;
            }
            Some("name") => name = Some(field.text().await.map_err(bad)?.trim().to_string()),
            Some("replace") => {
                let v = field.text().await.map_err(bad)?;
                replace = matches!(v.trim(), "true" | "1" | "on" | "yes");
            }
            _ => {}
        }
    }
    let Some(filename) = filename else {
        return Err(ApiError::bad_request("missing `file` field"));
    };
    let name = name
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| slug_from_filename(&filename));

    let corpus = st.corpora.install(&tmp.0, &name, replace).await?;
    drop(tmp);
    st.auth
        .audit(
            Some(&me.user.username),
            "corpus.install",
            Some(&corpus.name),
            Some(json!({ "file": filename, "replace": replace, "clips": corpus.clips })),
            Some(&ip),
        )
        .await;
    st.publish(Event::Corpus {
        event: CorpusEvent::Installed,
        name: corpus.name.clone(),
    });
    Ok(Json(corpus))
}

pub async fn delete(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath(name): ApiPath<String>,
) -> ApiResult<StatusCode> {
    st.corpora.delete(&name).await?;
    st.auth
        .audit(
            Some(&me.user.username),
            "corpus.delete",
            Some(&name),
            None,
            Some(&ip),
        )
        .await;
    st.publish(Event::Corpus {
        event: CorpusEvent::Removed,
        name,
    });
    Ok(StatusCode::NO_CONTENT)
}

pub async fn sources(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
) -> ApiResult<Json<Vec<SourceSummary>>> {
    Ok(Json(st.corpora.sources(&name).await?))
}

#[derive(Deserialize)]
pub struct ClipsQuery {
    #[serde(default)]
    pub source_id: Option<i64>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
}

pub async fn clips(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
    ApiQuery(q): ApiQuery<ClipsQuery>,
) -> ApiResult<Json<Vec<ClipEntry>>> {
    let kind = q.kind.as_deref().unwrap_or("all");
    let limit = q.limit.unwrap_or(200).min(2000);
    let offset = q.offset.unwrap_or(0);
    Ok(Json(
        st.corpora
            .clips(&name, q.source_id, q.q.as_deref(), kind, limit, offset)
            .await?,
    ))
}

pub async fn media(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath((name, source_id)): ApiPath<(String, i64)>,
    req: Request<Body>,
) -> ApiResult<Response> {
    let path = st.corpora.source_file(&name, source_id).await?;
    let res = match ServeFile::new(path).oneshot(req).await {
        Ok(res) => res,
        Err(never) => match never {},
    };
    Ok(res.into_response())
}

#[derive(Deserialize)]
pub struct WaveformQuery {
    pub source_id: i64,
    #[serde(default)]
    pub start: Option<f64>,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub buckets: Option<usize>,
    #[serde(default)]
    pub spectrogram: Option<String>,
}

fn compute_spectrogram(samples: &[f32], cols: usize) -> Value {
    const NFFT: usize = 256;
    const BINS: usize = 64;
    const SR: f64 = 16_000.0;
    const DB_MIN: f64 = -80.0;
    const DB_MAX: f64 = 0.0;

    let cols = cols.clamp(1, 512);
    if samples.len() < NFFT {
        return json!({
            "values": Vec::<Vec<f32>>::new(),
            "max_hz": SR / 2.0,
            "bins": BINS,
            "db_min": DB_MIN,
            "db_max": DB_MAX,
        });
    }
    let hann: Vec<f64> = (0..NFFT)
        .map(|i| 0.5 * (1.0 - (2.0 * std::f64::consts::PI * i as f64 / NFFT as f64).cos()))
        .collect();
    let max_pos = samples.len() - NFFT;
    let mut values: Vec<Vec<f32>> = Vec::with_capacity(cols);
    let mut buf = vec![0.0f64; NFFT];
    for c in 0..cols {
        let pos = if cols == 1 {
            0
        } else {
            c * max_pos / (cols - 1)
        };
        for i in 0..NFFT {
            let s = samples[pos + i];
            buf[i] = if s.is_finite() { s as f64 } else { 0.0 } * hann[i];
        }
        let spec = ytp_music::np::rfft(&buf, NFFT);
        // spec has NFFT/2 + 1 = 129 bins; downsample pairwise to 64 bins.
        let mut col = Vec::with_capacity(BINS);
        let step = (spec.len() - 1) / BINS;
        for b in 0..BINS {
            let lo = b * step;
            let hi = ((b + 1) * step).min(spec.len());
            let mut mag_sq = 0.0f64;
            for s in &spec[lo..hi] {
                let m = s.norm() / (NFFT as f64 * 0.5);
                mag_sq += m * m;
            }
            let rms = (mag_sq / (hi - lo).max(1) as f64).sqrt();
            let db = if rms > 1e-9 {
                (20.0 * rms.log10()).clamp(DB_MIN, DB_MAX)
            } else {
                DB_MIN
            };
            let norm = ((db - DB_MIN) / (DB_MAX - DB_MIN)).clamp(0.0, 1.0);
            col.push((norm * 1000.0).round() as f32 / 1000.0);
        }
        values.push(col);
    }
    json!({
        "values": values,
        "max_hz": SR / 2.0,
        "bins": BINS,
        "db_min": DB_MIN,
        "db_max": DB_MAX,
    })
}

pub async fn waveform(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
    ApiQuery(q): ApiQuery<WaveformQuery>,
) -> ApiResult<Json<Value>> {
    let start = q.start.unwrap_or(0.0);
    if !start.is_finite() || start < 0.0 {
        return Err(Error::invalid("start must be finite and >= 0").into());
    }
    let raw_duration = q.duration.unwrap_or(5.0);
    if !raw_duration.is_finite() {
        return Err(Error::invalid("duration must be finite").into());
    }
    let duration = raw_duration.clamp(0.05, 60.0);
    let buckets = q.buckets.unwrap_or(400).clamp(1, 2000);
    let want_spec = matches!(
        q.spectrogram.as_deref().map(str::trim),
        Some("1" | "true" | "yes" | "on")
    );

    let path = st.corpora.source_file(&name, q.source_id).await?;
    let mtime_secs = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let cache_key = crate::state::WaveformKey {
        corpus: name.clone(),
        source_id: q.source_id,
        mtime_secs,
        start_ms: (start * 1000.0).round() as u64,
        duration_ms: (duration * 1000.0).round() as u64,
    };

    let samples: std::sync::Arc<Vec<f32>> = if let Some(hit) = st.waveforms.get(&cache_key) {
        hit
    } else {
        let ffmpeg = st
            .config
            .ffmpeg
            .clone()
            .unwrap_or_else(|| PathBuf::from("ffmpeg"));
        let decoded = tokio::task::spawn_blocking(move || -> ytp_core::Result<Vec<f32>> {
            let mut cmd = std::process::Command::new(&ffmpeg);
            cmd.args([
                "-v",
                "error",
                "-nostdin",
                "-ss",
                &format!("{start:.4}"),
                "-t",
                &format!("{duration:.4}"),
                "-i",
            ])
            .arg(&path)
            .args(["-vn", "-ac", "1", "-ar", "16000", "-f", "f32le", "-"]);
            let out = proc::run(&mut cmd, Duration::from_secs(30), &|| true).map_err(|e| match e {
                RunError::Spawn(err) => Error::internal(format!("ffmpeg unavailable: {err}")),
                RunError::Timeout => Error::internal("ffmpeg timed out"),
                RunError::Cancelled => Error::internal("cancelled"),
            })?;
            if !out.success {
                return Err(Error::invalid(format!(
                    "ffmpeg failed: {}",
                    proc::trim_stderr(&out.stderr, 500)
                )));
            }
            Ok(out
                .stdout
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect())
        })
        .await
        .map_err(Error::internal)??;
        let arc = std::sync::Arc::new(decoded);
        st.waveforms.insert(cache_key, arc.clone());
        arc
    };

    let (peaks, values, peak_abs, spectrogram) = tokio::task::spawn_blocking(move || {
        let n = samples.len();
        let mut peaks = Vec::new();
        let mut values = Vec::new();
        let mut peak_abs = 0.0f32;
        if n > 0 {
            peaks.reserve(buckets);
            values.reserve(buckets);
            for b in 0..buckets {
                let lo = b * n / buckets;
                if lo >= n {
                    break;
                }
                let hi = ((b + 1) * n / buckets).max(lo + 1).min(n);
                let mut min = f32::INFINITY;
                let mut max = f32::NEG_INFINITY;
                for &s in &samples[lo..hi] {
                    let v = if s.is_finite() { s } else { 0.0 };
                    min = min.min(v);
                    max = max.max(v);
                }
                let a = min.abs().max(max.abs());
                peak_abs = peak_abs.max(a);
                peaks.push([min, max]);
                values.push(a);
            }
        }
        let spec = want_spec.then(|| compute_spectrogram(&samples, buckets.min(256)));
        (peaks, values, peak_abs, spec)
    })
    .await
    .map_err(Error::internal)?;

    let mut resp = json!({
        "start": start,
        "end": start + duration,
        "duration": duration,
        "peak": peak_abs,
        "peaks": peaks,
        "values": values,
    });
    if let Some(spec) = spectrogram {
        resp["spectrogram"] = spec;
    }
    Ok(Json(resp))
}

#[derive(Deserialize)]
pub struct AddClipBody {
    pub source_id: i64,
    #[serde(default)]
    pub kind: Option<String>,
    pub word: String,
    pub start_time: f64,
    pub end_time: f64,
}

pub async fn add_clip(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath(name): ApiPath<String>,
    ApiJson(body): ApiJson<AddClipBody>,
) -> ApiResult<Json<ClipEntry>> {
    let kind = body.kind.as_deref().unwrap_or("word");
    let clip = st
        .corpora
        .add_clip(
            &name,
            body.source_id,
            kind,
            &body.word,
            body.start_time,
            body.end_time,
        )
        .await?;
    st.jobs.drop_pool(&name);
    st.auth
        .audit(
            Some(&me.user.username),
            "corpus.add_clip",
            Some(&name),
            Some(json!({
                "id": clip.id,
                "kind": clip.kind,
                "word": clip.word,
                "source_id": clip.source_id,
            })),
            Some(&ip),
        )
        .await;
    Ok(Json(clip))
}

#[derive(Deserialize)]
pub struct KindQuery {
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateClipBody {
    #[serde(default)]
    pub kind: Option<String>,
    pub word: String,
    pub start_time: f64,
    pub end_time: f64,
}

pub async fn update_clip(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath((name, id)): ApiPath<(String, i64)>,
    ApiQuery(q): ApiQuery<KindQuery>,
    ApiJson(body): ApiJson<UpdateClipBody>,
) -> ApiResult<Json<ClipEntry>> {
    let kind = body
        .kind
        .as_deref()
        .or(q.kind.as_deref())
        .unwrap_or("word");
    let clip = st
        .corpora
        .update_clip(&name, id, kind, &body.word, body.start_time, body.end_time)
        .await?;
    st.jobs.drop_pool(&name);
    st.auth
        .audit(
            Some(&me.user.username),
            "corpus.edit_clip",
            Some(&name),
            Some(json!({
                "id": clip.id,
                "kind": clip.kind,
                "word": clip.word,
            })),
            Some(&ip),
        )
        .await;
    Ok(Json(clip))
}

pub async fn delete_clip(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath((name, id)): ApiPath<(String, i64)>,
    ApiQuery(q): ApiQuery<KindQuery>,
) -> ApiResult<StatusCode> {
    let kind = q.kind.as_deref().unwrap_or("word");
    st.corpora.delete_clip(&name, id, kind).await?;
    st.jobs.drop_pool(&name);
    st.auth
        .audit(
            Some(&me.user.username),
            "corpus.delete_clip",
            Some(&name),
            Some(json!({ "id": id, "kind": kind })),
            Some(&ip),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn diagnostics(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
) -> ApiResult<Json<Diagnostics>> {
    Ok(Json(st.corpora.diagnostics(&name).await?))
}

struct TempFileStream(tokio::sync::mpsc::Receiver<std::io::Result<Bytes>>);

impl futures_util::Stream for TempFileStream {
    type Item = std::io::Result<Bytes>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

/// `GET /api/corpora/{name}/export`: pack the corpus into a `.tar.zst` bundle and stream it.
pub async fn export(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
) -> ApiResult<Response> {
    let _ = st.corpora.get(&name).await?;
    let corpus_dir = st.corpora.dir(&name);
    let tmp_dir = st.config.data_dir.join("tmp");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let tmp = TempFile(tmp_dir.join(format!(
        "export-{}-{}-{:016x}.tar.zst",
        name,
        std::process::id(),
        rand::random::<u64>()
    )));
    let out_path2 = tmp.0.clone();
    tokio::task::spawn_blocking(move || ytp_corpus::bundle::pack_corpus(&corpus_dir, &out_path2))
        .await
        .map_err(Error::internal)??;

    let mut file = tokio::fs::File::open(&tmp.0).await.map_err(Error::from)?;
    let content_len = file.metadata().await.ok().map(|m| m.len());

    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(4);
    tokio::spawn(async move {
        let _tmp = tmp;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match file.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(Ok(Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    break;
                }
            }
        }
    });

    let mut res = Response::new(Body::from_stream(TempFileStream(rx)));
    *res.status_mut() = StatusCode::OK;
    let h = res.headers_mut();
    h.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/zstd"),
    );
    if let Some(len) = content_len {
        if let Ok(v) = axum::http::HeaderValue::from_str(&len.to_string()) {
            h.insert(axum::http::header::CONTENT_LENGTH, v);
        }
    }
    if let Ok(v) = axum::http::HeaderValue::from_str(&format!(
        "attachment; filename=\"{name}.tar.zst\""
    )) {
        h.insert(axum::http::header::CONTENT_DISPOSITION, v);
    }
    h.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(res)
}

/// `GET /api/corpora/{name}/clips/{id}/locate`
pub async fn locate_clip(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath((name, id)): ApiPath<(String, i64)>,
) -> ApiResult<Json<ytp_corpus::ClipLocation>> {
    let loc = st
        .corpora
        .locate_clip(&name, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(loc))
}

#[derive(Deserialize)]
pub struct SetClipRatingBody {
    pub word: String,
    #[serde(default)]
    pub score: Option<i64>,
    #[serde(default)]
    pub rating: Option<i64>,
}

/// `PUT /api/corpora/{name}/clips/{id}/rating`
pub async fn set_clip_rating(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath((name, id)): ApiPath<(String, i64)>,
    ApiJson(body): ApiJson<SetClipRatingBody>,
) -> ApiResult<Json<Value>> {
    let score = body
        .score
        .or(body.rating)
        .ok_or_else(|| Error::invalid("score is required"))?;
    let ratings = st
        .corpora
        .set_clip_rating(&name, &body.word, id, score)
        .await?;
    st.jobs.drop_pool(&name);
    st.auth
        .audit(
            Some(&me.user.username),
            "corpus.rate_clip",
            Some(&name),
            Some(json!({ "id": id, "word": body.word, "score": score })),
            Some(&ip),
        )
        .await;
    Ok(Json(json!({ "id": id, "ratings": ratings })))
}

// ── YTP / Say endpoints (corpus-scoped and legacy aliases) ───────────────────

async fn resolve_voice_opt(st: &AppState, requested: Option<&str>) -> ApiResult<String> {
    match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => {
            st.corpora
                .get(v)
                .await
                .map_err(|_| Error::not_found(format!("no corpus called {v:?}")))?;
            Ok(v.to_string())
        }
        None => st
            .corpora
            .list()
            .await?
            .into_iter()
            .next()
            .map(|c| c.name)
            .ok_or_else(|| Error::invalid("no corpus is installed").into()),
    }
}

#[derive(Deserialize, Default)]
pub struct VoiceOptQuery {
    #[serde(default, alias = "corpus")]
    pub voice: Option<String>,
}

pub async fn words(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
) -> ApiResult<Json<Value>> {
    let pool = st.jobs.pool(&st, &name).await?;
    let map: std::collections::BTreeMap<String, usize> = pool.word_counts().into_iter().collect();
    Ok(Json(json!({ "words": map })))
}

pub async fn words_legacy(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiQuery(q): ApiQuery<VoiceOptQuery>,
) -> ApiResult<Json<Value>> {
    let name = resolve_voice_opt(&st, q.voice.as_deref()).await?;
    let pool = st.jobs.pool(&st, &name).await?;
    let map: std::collections::BTreeMap<String, usize> = pool.word_counts().into_iter().collect();
    Ok(Json(json!({ "words": map })))
}

pub async fn noises(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
) -> ApiResult<Json<Value>> {
    let pool = st.jobs.pool(&st, &name).await?;
    let map: std::collections::BTreeMap<String, usize> = pool.noise_counts().into_iter().collect();
    Ok(Json(json!({ "noises": map })))
}

pub async fn noises_legacy(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiQuery(q): ApiQuery<VoiceOptQuery>,
) -> ApiResult<Json<Value>> {
    let name = resolve_voice_opt(&st, q.voice.as_deref()).await?;
    let pool = st.jobs.pool(&st, &name).await?;
    let map: std::collections::BTreeMap<String, usize> = pool.noise_counts().into_iter().collect();
    Ok(Json(json!({ "noises": map })))
}

#[derive(Deserialize, Default)]
pub struct SuggestQuery {
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default, alias = "corpus")]
    pub voice: Option<String>,
}

async fn do_suggest(st: &AppState, name: &str, q: SuggestQuery) -> ApiResult<Json<Value>> {
    let pool = st.jobs.pool(st, name).await?;
    let limit = q.limit.unwrap_or(10).clamp(1, 100);
    let res = tokio::task::spawn_blocking(move || pool.suggest(&q.context, &q.prefix, limit))
        .await
        .map_err(Error::internal)?;
    Ok(Json(json!({
        "continuations": res.continuations.into_iter().map(|c| json!({
            "word": c.word,
            "sources": c.sources,
        })).collect::<Vec<_>>(),
        "matched_len": res.matched_len,
        "words": res.words.into_iter().map(|w| json!({
            "word": w.word,
            "clips": w.clips,
        })).collect::<Vec<_>>(),
    })))
}

pub async fn suggest(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
    ApiQuery(q): ApiQuery<SuggestQuery>,
) -> ApiResult<Json<Value>> {
    do_suggest(&st, &name, q).await
}

pub async fn suggest_legacy(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiQuery(q): ApiQuery<SuggestQuery>,
) -> ApiResult<Json<Value>> {
    let name = resolve_voice_opt(&st, q.voice.as_deref()).await?;
    do_suggest(&st, &name, q).await
}

async fn do_clips_for_word(st: &AppState, name: &str, word: &str) -> ApiResult<Json<Value>> {
    let pool = st.jobs.pool(st, name).await?;
    let key = word.trim().to_lowercase();
    let clips: Vec<Value> = pool
        .word_clips(&key)
        .into_iter()
        .filter_map(|c| {
            let id = c.id?;
            let score = pool.vote(&key, id);
            let source = std::path::Path::new(&c.source_file)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&c.source_file);
            Some(json!({
                "id": id,
                "source_id": c.source_id,
                "source": source,
                "start": c.start_time,
                "end": c.end_time,
                "clean": !c.bleed_risk,
                "score": score,
                "reports": 0,
                "vetoed": score < 0,
            }))
        })
        .collect();
    Ok(Json(json!({
        "corpus": name,
        "clips": clips,
    })))
}

pub async fn clips_for_word(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath((name, word)): ApiPath<(String, String)>,
) -> ApiResult<Json<Value>> {
    do_clips_for_word(&st, &name, &word).await
}

pub async fn clips_for_word_legacy(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(word): ApiPath<String>,
    ApiQuery(q): ApiQuery<VoiceOptQuery>,
) -> ApiResult<Json<Value>> {
    let name = resolve_voice_opt(&st, q.voice.as_deref()).await?;
    do_clips_for_word(&st, &name, &word).await
}

#[derive(Deserialize)]
pub struct RateBody {
    pub word: String,
    #[serde(default)]
    pub clips: Vec<i64>,
    #[serde(default)]
    pub clip_id: Option<i64>,
    #[serde(default)]
    pub rating: Option<i64>,
    #[serde(default)]
    pub score: Option<i64>,
    #[serde(default, alias = "corpus")]
    pub voice: Option<String>,
}

async fn do_rate(
    st: &AppState,
    ip: &str,
    me: &CurrentUser,
    name: &str,
    body: RateBody,
) -> ApiResult<Json<Value>> {
    let mut ids = body.clips;
    if let Some(cid) = body.clip_id {
        if !ids.contains(&cid) {
            ids.push(cid);
        }
    }
    if ids.is_empty() {
        return Err(Error::invalid("clips is required").into());
    }
    let score = body
        .rating
        .or(body.score)
        .ok_or_else(|| Error::invalid("rating is required"))?;
    let mut scores = serde_json::Map::new();
    for cid in &ids {
        st.corpora
            .set_clip_rating(name, &body.word, *cid, score)
            .await?;
        scores.insert(cid.to_string(), json!(score));
    }
    st.jobs.drop_pool(name);
    st.auth
        .audit(
            Some(&me.user.username),
            "corpus.rate",
            Some(name),
            Some(json!({ "word": body.word, "clips": ids, "score": score })),
            Some(ip),
        )
        .await;
    Ok(Json(json!({
        "status": "ok",
        "word": body.word,
        "scores": scores,
    })))
}

pub async fn rate(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath(name): ApiPath<String>,
    ApiJson(body): ApiJson<RateBody>,
) -> ApiResult<Json<Value>> {
    do_rate(&st, &ip, &me, &name, body).await
}

pub async fn rate_legacy(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiJson(body): ApiJson<RateBody>,
) -> ApiResult<Json<Value>> {
    let name = resolve_voice_opt(&st, body.voice.as_deref()).await?;
    do_rate(&st, &ip, &me, &name, body).await
}

#[derive(Deserialize)]
pub struct BoundaryBody {
    #[serde(default)]
    pub clip_id: Option<i64>,
    #[serde(default)]
    pub clips: Vec<i64>,
    #[serde(default)]
    pub fault: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub word: Option<String>,
    #[serde(default, alias = "corpus")]
    pub voice: Option<String>,
}

async fn do_boundary(
    st: &AppState,
    ip: &str,
    me: &CurrentUser,
    name: &str,
    body: BoundaryBody,
) -> ApiResult<Json<Value>> {
    let mut ids = body.clips;
    if let Some(cid) = body.clip_id {
        if !ids.contains(&cid) {
            ids.push(cid);
        }
    }
    if ids.is_empty() {
        return Err(Error::invalid("clip_id is required").into());
    }
    let fault = body
        .fault
        .or(body.kind)
        .ok_or_else(|| Error::invalid("fault is required"))?;
    let mut reports = serde_json::Map::new();
    let mut total = 0i64;
    for cid in &ids {
        let count = st
            .corpora
            .add_boundary_report(name, *cid, &fault, body.word.as_deref())
            .await?;
        reports.insert(cid.to_string(), json!(count));
        total = count;
    }
    st.jobs.drop_pool(name);
    st.auth
        .audit(
            Some(&me.user.username),
            "corpus.boundary",
            Some(name),
            Some(json!({ "clips": ids, "fault": fault, "word": body.word })),
            Some(ip),
        )
        .await;
    Ok(Json(json!({
        "status": "ok",
        "reports": reports,
        "total": total,
    })))
}

pub async fn boundary(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath(name): ApiPath<String>,
    ApiJson(body): ApiJson<BoundaryBody>,
) -> ApiResult<Json<Value>> {
    do_boundary(&st, &ip, &me, &name, body).await
}

pub async fn boundary_legacy(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiJson(body): ApiJson<BoundaryBody>,
) -> ApiResult<Json<Value>> {
    let name = resolve_voice_opt(&st, body.voice.as_deref()).await?;
    do_boundary(&st, &ip, &me, &name, body).await
}

async fn read_corpus_settings(st: &AppState, name: &str) -> ApiResult<Value> {
    let mode = st
        .corpora
        .get_setting(name, "splice_mode")
        .await?
        .filter(|m| matches!(m.as_str(), "strict" | "loose" | "desperate"))
        .unwrap_or_else(|| "strict".to_string());
    let max_units: usize = st
        .corpora
        .get_setting(name, "max_units")
        .await?
        .and_then(|s| s.parse().ok())
        .map(|u: usize| u.clamp(2, 24))
        .unwrap_or(6);
    Ok(json!({
        "splice_mode": mode,
        "mode": mode,
        "max_units": max_units,
        "units": max_units,
        "min": 2,
        "max": 24,
        "default": 6,
    }))
}

pub async fn get_settings(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(read_corpus_settings(&st, &name).await?))
}

#[derive(Deserialize)]
pub struct SaveCorpusSettingsBody {
    #[serde(default, alias = "mode")]
    pub splice_mode: Option<String>,
    #[serde(default, alias = "units")]
    pub max_units: Option<usize>,
    #[serde(default, alias = "corpus")]
    pub voice: Option<String>,
}

async fn write_corpus_settings(
    st: &AppState,
    ip: &str,
    me: &CurrentUser,
    name: &str,
    body: SaveCorpusSettingsBody,
) -> ApiResult<Json<Value>> {
    if let Some(m) = body.splice_mode.as_deref().map(str::trim) {
        let lower = m.to_ascii_lowercase();
        if !matches!(lower.as_str(), "strict" | "loose" | "desperate") {
            return Err(Error::invalid("splice_mode must be 'strict', 'loose', or 'desperate'").into());
        }
        st.corpora.set_setting(name, "splice_mode", &lower).await?;
    }
    if let Some(u) = body.max_units {
        let clamped = u.clamp(2, 24);
        st.corpora
            .set_setting(name, "max_units", &clamped.to_string())
            .await?;
    }
    st.jobs.drop_pool(name);
    let resp = read_corpus_settings(st, name).await?;
    st.auth
        .audit(
            Some(&me.user.username),
            "corpus.settings",
            Some(name),
            Some(resp.clone()),
            Some(ip),
        )
        .await;
    Ok(Json(resp))
}

pub async fn save_settings(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath(name): ApiPath<String>,
    ApiJson(body): ApiJson<SaveCorpusSettingsBody>,
) -> ApiResult<Json<Value>> {
    write_corpus_settings(&st, &ip, &me, &name, body).await
}

pub async fn get_splice_mode_legacy(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiQuery(q): ApiQuery<VoiceOptQuery>,
) -> ApiResult<Json<Value>> {
    let name = resolve_voice_opt(&st, q.voice.as_deref()).await?;
    Ok(Json(read_corpus_settings(&st, &name).await?))
}

pub async fn set_splice_mode_legacy(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiJson(body): ApiJson<SaveCorpusSettingsBody>,
) -> ApiResult<Json<Value>> {
    let name = resolve_voice_opt(&st, body.voice.as_deref()).await?;
    write_corpus_settings(&st, &ip, &me, &name, body).await
}

pub async fn get_max_units_legacy(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiQuery(q): ApiQuery<VoiceOptQuery>,
) -> ApiResult<Json<Value>> {
    let name = resolve_voice_opt(&st, q.voice.as_deref()).await?;
    Ok(Json(read_corpus_settings(&st, &name).await?))
}

pub async fn set_max_units_legacy(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiJson(body): ApiJson<SaveCorpusSettingsBody>,
) -> ApiResult<Json<Value>> {
    let name = resolve_voice_opt(&st, body.voice.as_deref()).await?;
    write_corpus_settings(&st, &ip, &me, &name, body).await
}

// ── Pronunciations ───────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct PronunciationBody {
    pub value: String,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct PronunciationScopeQuery {
    #[serde(default)]
    pub scope: Option<String>,
}

fn pronunciation_csv_path(st: &AppState, name: &str, scope: &str) -> Result<PathBuf, Error> {
    match scope {
        "all" => Ok(st.config.data_dir.join(ytp_corpus::data::PRONUNCIATIONS)),
        "voice" => Ok(st.corpora.dir(name).join(ytp_corpus::data::PRONUNCIATIONS)),
        _ => Err(Error::invalid("scope must be 'all' or 'voice'")),
    }
}

/// `POST /api/corpora/{name}/pronunciations/{word}/try`
pub async fn pronunciation_try(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath((name, word)): ApiPath<(String, String)>,
    ApiJson(body): ApiJson<PronunciationBody>,
) -> ApiResult<Json<Value>> {
    let pool = st.jobs.pool(&st, &name).await?;
    let res = tokio::task::spawn_blocking(move || {
        let _scope = pool.scope();
        ytp_text::userdict::try_pronunciation(&word, &body.value)
    })
    .await
    .map_err(Error::internal)?
    .map_err(Error::invalid)?;
    Ok(Json(res.to_json()))
}

/// `PUT /api/corpora/{name}/pronunciations/{word}`
pub async fn pronunciation_save(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath((name, word)): ApiPath<(String, String)>,
    ApiJson(body): ApiJson<PronunciationBody>,
) -> ApiResult<Json<Value>> {
    let _ = st.corpora.get(&name).await?;
    let scope = body
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("all")
        .to_string();
    let csv_path = pronunciation_csv_path(&st, &name, &scope)?;
    let pool = st.jobs.pool(&st, &name).await?;
    let word2 = word.clone();
    let val2 = body.value.clone();
    let tried = tokio::task::spawn_blocking(move || -> ytp_core::Result<ytp_text::userdict::TryPronunciation> {
        let _scope = pool.scope();
        let res = ytp_text::userdict::try_pronunciation(&word2, &val2).map_err(Error::invalid)?;
        ytp_text::userdict::write_entry(&csv_path, &res.word, &res.stored)?;
        Ok(res)
    })
    .await
    .map_err(Error::internal)??;

    if scope == "all" {
        st.jobs.clear_pools();
    } else {
        st.jobs.drop_pool(&name);
    }
    st.auth
        .audit(
            Some(&me.user.username),
            "corpus.pronunciation_save",
            Some(&name),
            Some(json!({ "word": tried.word, "stored": tried.stored, "scope": scope })),
            Some(&ip),
        )
        .await;
    Ok(Json(json!({
        "word": tried.word,
        "phones": tried.phones,
        "stored": tried.stored,
        "scope": scope,
    })))
}

/// `DELETE /api/corpora/{name}/pronunciations/{word}?scope=all|voice`
pub async fn pronunciation_delete(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath((name, word)): ApiPath<(String, String)>,
    ApiQuery(q): ApiQuery<PronunciationScopeQuery>,
) -> ApiResult<Json<Value>> {
    let _ = st.corpora.get(&name).await?;
    let scope = q
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("all")
        .to_string();
    let csv_path = pronunciation_csv_path(&st, &name, &scope)?;
    let clean = word.trim().to_lowercase();
    let clean2 = clean.clone();
    tokio::task::spawn_blocking(move || ytp_text::userdict::delete_entry(&csv_path, &clean2))
        .await
        .map_err(Error::internal)?
        .map_err(Error::from)?;

    if scope == "all" {
        st.jobs.clear_pools();
    } else {
        st.jobs.drop_pool(&name);
    }
    st.auth
        .audit(
            Some(&me.user.username),
            "corpus.pronunciation_delete",
            Some(&name),
            Some(json!({ "word": clean, "scope": scope })),
            Some(&ip),
        )
        .await;
    Ok(Json(json!({ "word": clean })))
}
