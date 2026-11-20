use std::path::PathBuf;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Multipart, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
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

    let path = st.corpora.source_file(&name, q.source_id).await?;
    let ffmpeg = st
        .config
        .ffmpeg
        .clone()
        .unwrap_or_else(|| PathBuf::from("ffmpeg"));

    let peaks = tokio::task::spawn_blocking(move || -> ytp_core::Result<Vec<[f32; 2]>> {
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
        let samples: Vec<f32> = out
            .stdout
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        let n = samples.len();
        if n == 0 {
            return Ok(Vec::new());
        }
        Ok((0..buckets)
            .filter_map(|b| {
                let lo = b * n / buckets;
                if lo >= n {
                    return None;
                }
                let hi = ((b + 1) * n / buckets).max(lo + 1).min(n);
                let mut min = f32::INFINITY;
                let mut max = f32::NEG_INFINITY;
                for &s in &samples[lo..hi] {
                    let v = if s.is_finite() { s } else { 0.0 };
                    min = min.min(v);
                    max = max.max(v);
                }
                Some([min, max])
            })
            .collect())
    })
    .await
    .map_err(Error::internal)??;

    Ok(Json(json!({
        "start": start,
        "duration": duration,
        "peaks": peaks,
    })))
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
