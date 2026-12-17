//! Neural TTS (`GET /api/synth/info`, `POST /api/synth/generate`, `GET /api/synth/audio/{file}`)
//! and forced alignment (`GET|POST /api/corpora/{name}/sources/{id}/align`) bridges.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderValue, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tower::ServiceExt;
use tower_http::services::ServeFile;
use ytp_core::Error;

use crate::auth::CurrentUser;
use crate::error::{ApiError, ApiJson, ApiPath, ApiQuery, ApiResult};
use crate::AppState;

const BUILTIN_TAGS: &[&str] = &[
    "[laugh]",
    "[chuckle]",
    "[sigh]",
    "[gasp]",
    "[cough]",
    "[clear throat]",
    "[giggle]",
    "[groan]",
];

#[derive(Deserialize, Default)]
pub struct SynthInfoQuery {
    #[serde(default, alias = "corpus")]
    pub voice: Option<String>,
}

fn python_bin() -> String {
    std::env::var("YTP_PYTHON")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "python3".into())
}

fn check_python_module(module: &str) -> bool {
    Command::new(python_bin())
        .args(["-c", &format!("import {module}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn synth_runtime_available() -> (bool, Option<String>) {
    (true, None)
}

fn align_runtime_available() -> (bool, Option<String>) {
    if std::env::var("YTP_ALIGN_CMD")
        .ok()
        .is_some_and(|s| !s.trim().is_empty())
    {
        return (true, None);
    }
    if check_python_module("torchaudio") {
        (true, None)
    } else {
        (
            false,
            Some("Python forced aligner (torchaudio / YTP_ALIGN_CMD) is not installed".into()),
        )
    }
}

async fn pick_voice(st: &AppState, requested: Option<&str>) -> ApiResult<String> {
    match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => {
            st.corpora
                .get(v)
                .await
                .map_err(|_| Error::not_found(format!("no corpus called {v:?} is installed")))?;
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

fn inspect_voice_dir(dir: &Path) -> (bool, Option<Value>, Vec<Value>) {
    let voice_dir = dir.join("voice");
    let voice_json_path = voice_dir.join("voice.json");
    let voice_manifest = std::fs::read(&voice_json_path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .filter(|v| v.is_object());

    let has_merged_model = voice_dir.join("model").join("config.json").is_file();
    let has_adapter = voice_dir.join("adapter.safetensors").is_file()
        || dir.join("adapter.safetensors").is_file();

    let mut tones = Vec::new();
    let refs_dir = voice_dir.join("refs");
    if let Ok(rd) = std::fs::read_dir(&refs_dir) {
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.is_file()
                    && p.extension()
                        .and_then(|x| x.to_str())
                        .is_some_and(|x| x.eq_ignore_ascii_case("wav"))
                {
                    p.file_stem().and_then(|s| s.to_str()).map(str::to_string)
                } else {
                    None
                }
            })
            .collect();
        names.sort();
        for id in names {
            let label = id.replace(['_', '-'], " ");
            tones.push(json!({ "id": id, "label": label }));
        }
    }

    let trained = has_merged_model || has_adapter;
    (trained, voice_manifest, tones)
}

/// `GET /api/synth/info?voice=`
pub async fn info(
    State(st): State<AppState>,
    _me: CurrentUser,
    ApiQuery(q): ApiQuery<SynthInfoQuery>,
) -> ApiResult<Json<Value>> {
    let corpus = pick_voice(&st, q.voice.as_deref()).await?;
    let dir = st.corpora.dir(&corpus);
    let train_command = format!(
        "python3 tools/synth/train_qwen_voice.py --corpus {}",
        dir.display()
    );
    let pool = st.jobs.pool(&st, &corpus).await.ok();
    let noises: BTreeMap<String, usize> = pool
        .as_ref()
        .map(|p| p.noise_counts().into_iter().collect())
        .unwrap_or_default();

    let synth = st.synth.clone();
    let (trained, voice_manifest, tones, available, reason, model_downloaded) =
        tokio::task::spawn_blocking(move || {
            let (trained, manifest, tones) = inspect_voice_dir(&dir);
            let (available, reason) = synth_runtime_available();
            let model_downloaded = synth.is_model_downloaded(&dir, manifest.as_ref());
            (
                trained,
                manifest,
                tones,
                available,
                reason,
                model_downloaded,
            )
        })
        .await
        .map_err(Error::internal)?;

    let mode = if trained { "fine-tuned" } else { "zero-shot" };
    let device = st.synth.device_name();
    Ok(Json(json!({
        "corpus": corpus,
        "corpus_name": corpus,
        "trained": trained,
        "mode": mode,
        "available": available,
        "backend": "qwen3-tts-rs",
        "device": device,
        "model_downloaded": model_downloaded,
        "reason": reason,
        "voice": voice_manifest,
        "tones": tones,
        "noises": noises,
        "builtin_tags": BUILTIN_TAGS,
        "train_command": train_command,
    })))
}

#[derive(Deserialize)]
pub struct SynthGenerateBody {
    pub text: String,
    #[serde(default)]
    pub options: Option<Value>,
    #[serde(default)]
    pub voice: Option<String>,
    #[serde(default)]
    pub corpus: Option<String>,
}

fn parse_http_url(base_url: &str) -> Result<(String, u16, String, String), ApiError> {
    let rest = base_url.trim().strip_prefix("http://").ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "unavailable",
            format!("YTP_SYNTH_URL must start with http:// (got {base_url:?})"),
        )
    })?;
    let (authority, base_path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{}", p.trim_matches('/'))),
        None => (rest, String::new()),
    };
    let req_path = if base_path.is_empty() || base_path == "/" {
        "/generate".to_string()
    } else {
        format!("{base_path}/generate")
    };
    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let (ip6, tail) = after_bracket.split_once(']').ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                format!("invalid YTP_SYNTH_URL authority: {authority}"),
            )
        })?;
        let port = match tail.strip_prefix(':') {
            Some(p) => p.parse::<u16>().map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "unavailable",
                    format!("invalid YTP_SYNTH_URL port: {authority}"),
                )
            })?,
            None => 80,
        };
        (ip6.to_string(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p.parse::<u16>().map_err(|_| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "unavailable",
                format!("invalid YTP_SYNTH_URL port: {authority}"),
            )
        })?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), 80)
    };
    if host.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "unavailable",
            format!("missing host in YTP_SYNTH_URL: {base_url}"),
        ));
    }
    Ok((host, port, authority.to_string(), req_path))
}

fn decode_chunked(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let pos = data.windows(2).position(|w| w == b"\r\n")?;
        let size_line = std::str::from_utf8(&data[..pos]).ok()?;
        let size_hex = size_line.split(';').next()?.trim();
        let size = usize::from_str_radix(size_hex, 16).ok()?;
        data = &data[pos + 2..];
        if size == 0 {
            return Some(out);
        }
        if data.len() < size + 2 {
            return None;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

async fn post_synth_http(base_url: &str, payload: &Value) -> Result<Value, ApiError> {
    let (host, port, host_header, path) = parse_http_url(base_url)?;
    let body = serde_json::to_vec(payload).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("failed to serialize synth payload: {e}"),
        )
    })?;

    let mut stream = tokio::time::timeout(
        Duration::from_secs(10),
        TcpStream::connect((host.as_str(), port)),
    )
    .await
    .map_err(|_| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "timed out connecting to neural TTS daemon (YTP_SYNTH_URL)",
        )
    })?
    .map_err(|e| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            format!("failed to connect to neural TTS daemon: {e}"),
        )
    })?;

    let header_bytes = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_header}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(header_bytes.as_bytes())
        .await
        .and_then(|_| Ok(()))
        .map_err(|e| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "synth_failed",
                format!("failed sending request to neural TTS daemon: {e}"),
            )
        })?;
    stream.write_all(&body).await.map_err(|e| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "synth_failed",
            format!("failed sending body to neural TTS daemon: {e}"),
        )
    })?;

    let mut raw = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(600),
        stream.take(64 * 1024 * 1024).read_to_end(&mut raw),
    )
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::GATEWAY_TIMEOUT,
                "synth_timeout",
                "neural TTS daemon timed out",
            )
        })?
        .map_err(|e| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "synth_failed",
                format!("failed reading response from neural TTS daemon: {e}"),
            )
        })?;

    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "bad_response",
                "neural TTS daemon returned malformed HTTP response",
            )
        })?;
    let head = std::str::from_utf8(&raw[..sep]).unwrap_or("");
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(502);
    let is_chunked = lines.any(|l| {
        l.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    let raw_body = &raw[sep + 4..];
    let decoded;
    let body_bytes = if is_chunked {
        decoded = decode_chunked(raw_body).ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "bad_response",
                "neural TTS daemon returned invalid chunked encoding",
            )
        })?;
        decoded.as_slice()
    } else {
        raw_body
    };

    if !(200..300).contains(&status_code) {
        let msg = serde_json::from_slice::<Value>(body_bytes)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| String::from_utf8_lossy(body_bytes).trim().to_string());
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "synth_failed",
            format!("neural TTS failed (HTTP {status_code}): {msg}"),
        ));
    }

    serde_json::from_slice::<Value>(body_bytes).map_err(|e| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "bad_response",
            format!("neural TTS returned invalid JSON: {e}"),
        )
    })
}

fn rewrite_audio_urls(out: &mut Value) {
    let Some(obj) = out.as_object_mut() else {
        return;
    };
    for (file_key, url_key) in [("audio_file", "audio_url"), ("mp3_file", "mp3_url")] {
        if obj.get(url_key).is_some_and(|v| !v.is_null()) {
            continue;
        }
        if let Some(name) = obj
            .get(file_key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .and_then(|p| Path::new(p).file_name())
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
        {
            obj.insert(
                url_key.to_string(),
                json!(format!("/api/synth/audio/{name}")),
            );
        }
    }
}

/// `POST /api/synth/generate`
pub async fn generate(
    State(st): State<AppState>,
    _me: CurrentUser,
    ApiJson(body): ApiJson<SynthGenerateBody>,
) -> ApiResult<Json<Value>> {
    let text = body.text.trim();
    if text.is_empty() {
        return Err(Error::invalid("text is empty").into());
    }
    let requested = body.voice.as_deref().or(body.corpus.as_deref());
    let corpus = pick_voice(&st, requested).await?;
    let corpus_dir = st.corpora.dir(&corpus);
    let output_dir = st.config.data_dir.join("output/synth");
    tokio::fs::create_dir_all(&output_dir)
        .await
        .map_err(Error::from)?;
    let options_val = body.options.unwrap_or_else(|| json!({}));
    let payload = json!({
        "text": text,
        "corpus": corpus,
        "corpus_dir": corpus_dir,
        "output_dir": output_dir,
        "options": options_val,
    });

    let mut out = if let Some(base_url) = env_non_empty("YTP_SYNTH_URL") {
        post_synth_http(&base_url, &payload).await?
    } else if let Some(cmd_str) = env_non_empty("YTP_SYNTH_CMD") {
        tokio::task::spawn_blocking(move || -> Result<Value, ApiError> {
            use std::io::Write;
            use std::process::Stdio;
            let mut child = Command::new(&cmd_str)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| {
                    ApiError::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "unavailable",
                        format!("failed to start neural TTS runtime: {e}"),
                    )
                })?;
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(payload.to_string().as_bytes());
            }
            let output = child.wait_with_output().map_err(|e| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    format!("neural TTS runtime failed: {e}"),
                )
            })?;
            if !output.status.success() {
                let err = String::from_utf8_lossy(&output.stderr);
                return Err(ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "synth_failed",
                    format!("neural TTS failed: {}", err.trim()),
                ));
            }
            serde_json::from_slice::<Value>(&output.stdout).map_err(|e| {
                ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "bad_response",
                    format!("neural TTS returned invalid JSON: {e}"),
                )
            })
        })
        .await
        .map_err(Error::internal)??
    } else {
        let synth = st.synth.clone();
        let options: ytp_synth::SynthOptions =
            serde_json::from_value(options_val).unwrap_or_default();
        let req = ytp_synth::SynthRequest {
            text: text.to_string(),
            corpus_dir,
            output_dir,
            options,
        };
        tokio::task::spawn_blocking(move || -> Result<Value, ApiError> {
            let result = synth.generate(&req).map_err(|e| {
                ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "synth_failed",
                    format!("native Qwen3-TTS failed: {e}"),
                )
            })?;
            serde_json::to_value(result).map_err(|e| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    format!("failed to serialize synth result: {e}"),
                )
            })
        })
        .await
        .map_err(Error::internal)??
    };

    rewrite_audio_urls(&mut out);
    Ok(Json(out))
}

/// `GET /api/synth/audio/{file}`
pub async fn audio(
    State(st): State<AppState>,
    _me: CurrentUser,
    ApiPath(file): ApiPath<String>,
    req: Request<Body>,
) -> ApiResult<Response> {
    if file.is_empty()
        || file == "."
        || file == ".."
        || file.contains('/')
        || file.contains('\\')
        || file.contains("..")
        || file.contains('\0')
    {
        return Err(Error::invalid("invalid synth audio filename").into());
    }
    let path = st.config.data_dir.join("output/synth").join(&file);
    if !path.is_file() {
        return Err(ApiError::not_found());
    }
    let mime = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("wav") => "audio/wav",
        Some("mp3") => "audio/mpeg",
        _ => "application/octet-stream",
    };
    let res = match ServeFile::new(path).oneshot(req).await {
        Ok(res) => res,
        Err(never) => match never {},
    };
    let mut res = res.into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    Ok(res)
}

/// `GET /api/corpora/{name}/sources/{id}/align`
pub async fn align_status(
    State(st): State<AppState>,
    _me: CurrentUser,
    ApiPath((name, source_id)): ApiPath<(String, i64)>,
) -> ApiResult<Json<Value>> {
    // Ensure source exists in corpus.
    let _ = st.corpora.source_file(&name, source_id).await?;
    let pool = st.jobs.pool(&st, &name).await?;

    let (available, reason, pending, no_pronunciation, unknown_words, total) =
        tokio::task::spawn_blocking(move || {
            let _scope = pool.scope();
            let mut pending = 0usize;
            let mut no_pron = 0usize;
            let mut total = 0usize;
            let mut unknown = BTreeSet::new();

            for c in &pool.clips {
                if c.source_id != source_id {
                    continue;
                }
                total += 1;
                if c.phones.is_some() {
                    continue;
                }
                let w = c.word.to_lowercase();
                if ytp_text::word_to_phonemes(&w).is_none() {
                    no_pron += 1;
                    unknown.insert(w);
                } else {
                    pending += 1;
                }
            }
            let (available, reason) = align_runtime_available();
            let unknown_words: Vec<String> = unknown.into_iter().take(200).collect();
            (available, reason, pending, no_pron, unknown_words, total)
        })
        .await
        .map_err(Error::internal)?;

    Ok(Json(json!({
        "available": available,
        "reason": reason,
        "pending": pending,
        "stale": 0,
        "no_pronunciation": no_pronunciation,
        "unknown_words": unknown_words,
        "corpus": name,
        "running": false,
        "done": total.saturating_sub(pending + no_pronunciation),
        "total": total,
        "result": Value::Null,
        "error": Value::Null,
    })))
}

#[derive(Deserialize, Default)]
pub struct AlignTriggerQuery {
    #[serde(default)]
    pub redo: Option<String>,
}

/// `POST /api/corpora/{name}/sources/{id}/align`
pub async fn align_trigger(
    State(st): State<AppState>,
    _me: CurrentUser,
    ApiPath((name, source_id)): ApiPath<(String, i64)>,
    ApiQuery(q): ApiQuery<AlignTriggerQuery>,
) -> ApiResult<Json<Value>> {
    let _ = st.corpora.source_file(&name, source_id).await?;
    let cmd_str = std::env::var("YTP_ALIGN_CMD")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let Some(cmd_str) = cmd_str else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "forced aligner runtime is not configured (set YTP_ALIGN_CMD to enable alignment)",
        ));
    };

    let redo = matches!(
        q.redo.as_deref().map(str::trim),
        Some("1" | "true" | "yes" | "on")
    );
    let corpus_dir = st.corpora.dir(&name);
    let st2 = st.clone();
    let name2 = name.clone();
    tokio::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            let mut cmd = Command::new(&cmd_str);
            cmd.arg("--corpus-dir")
                .arg(&corpus_dir)
                .arg("--source-id")
                .arg(source_id.to_string());
            if redo {
                cmd.arg("--redo");
            }
            let _ = cmd.status();
        })
        .await;
        st2.jobs.drop_pool(&name2);
    });

    Ok(Json(json!({
        "started": true,
        "source_id": source_id,
        "corpus": name,
    })))
}
