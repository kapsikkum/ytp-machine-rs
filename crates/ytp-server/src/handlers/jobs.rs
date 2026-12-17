//! `POST /api/ytp/generate`, `GET|DELETE /api/jobs/:id`, `GET /api/jobs/:id/result`.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use tower::ServiceExt;
use tower_http::services::ServeFile;
use ytp_auth::Permission;
use ytp_core::{Error, JobState};

use crate::auth::{ClientIp, CurrentUser};
use crate::error::{ApiError, ApiJson, ApiPath, ApiQuery, ApiResult};
use crate::jobs::{check_options, check_text, JobRecord, NewJob};
use crate::AppState;

#[derive(Deserialize)]
pub struct GenerateBody {
    pub text: String,
    /// Corpus to speak in; the first installed one when omitted.
    #[serde(default)]
    pub voice: Option<String>,
    #[serde(default)]
    pub captions: Option<bool>,
    #[serde(default)]
    pub options: Option<Value>,
}

#[derive(Deserialize, Default)]
pub struct GenerateQuery {
    #[serde(default)]
    pub wait: Option<String>,
    #[serde(default)]
    pub timeout: Option<f64>,
}

fn is_truthy(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

async fn resolve_voice(st: &AppState, requested: Option<&str>) -> ApiResult<String> {
    match requested.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => {
            st.corpora
                .get(v)
                .await
                .map_err(|_| Error::invalid(format!("no corpus called {v:?} is installed")))?;
            Ok(v.to_string())
        }
        None => Ok(st
            .corpora
            .list()
            .await?
            .into_iter()
            .next()
            .map(|c| c.name)
            .ok_or_else(|| Error::invalid("no corpus is installed"))?),
    }
}

pub async fn generate(
    State(st): State<AppState>,
    me: CurrentUser,
    ApiQuery(q): ApiQuery<GenerateQuery>,
    ApiJson(body): ApiJson<GenerateBody>,
) -> ApiResult<Json<Value>> {
    let text = check_text(&body.text)?;
    let voice = resolve_voice(&st, body.voice.as_deref()).await?;
    let options = match body.options {
        None | Some(Value::Null) => json!({}),
        Some(v @ Value::Object(_)) => v,
        Some(_) => return Err(Error::invalid("options must be an object").into()),
    };
    check_options(&options)?;
    let rec = st.jobs.submit(
        &me,
        NewJob {
            text,
            voice,
            captions: body.captions.unwrap_or(true),
            options,
        },
    )?;
    if is_truthy(q.wait.as_deref()) {
        let secs = q.timeout.unwrap_or(30.0).clamp(0.1, 120.0);
        if let Some(done) = st
            .jobs
            .wait_for_finish(&rec.id, Duration::from_secs_f64(secs))
            .await
        {
            let mut v = serde_json::to_value(&done).map_err(Error::internal)?;
            if let Some(obj) = v.as_object_mut() {
                obj.insert("job_id".into(), json!(done.id));
            }
            return Ok(Json(v));
        }
    }
    Ok(Json(crate::jobs::accepted(&rec)))
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum BatchItem {
    Text(String),
    Spec {
        text: String,
        #[serde(default)]
        voice: Option<String>,
        #[serde(default)]
        captions: Option<bool>,
        #[serde(default)]
        options: Option<Value>,
    },
}

#[derive(Deserialize)]
pub struct BatchBody {
    pub sentences: Vec<BatchItem>,
    #[serde(default)]
    pub voice: Option<String>,
    #[serde(default)]
    pub captions: Option<bool>,
    #[serde(default)]
    pub options: Option<Value>,
    #[serde(default)]
    pub webhook_url: Option<String>,
}

const MAX_BATCH_SIZE: usize = 50;

/// Returns `true` if `ip` is loopback, private, link-local, multicast,
/// unspecified, CGNAT, ULA, or otherwise non-globally-routable.
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_blocked_v4(mapped);
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // fc00::/7 unique local
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || (v6.segments()[0] & 0xffc0) == 0xfec0 // fec0::/10 site-local
        }
    }
}

fn is_blocked_v4(v4: Ipv4Addr) -> bool {
    let [a, b, _, _] = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_unspecified()
        || v4.is_multicast()
        || a == 0 // 0.0.0.0/8
        || (a == 100 && (64..=127).contains(&b)) // 100.64.0.0/10 CGNAT
        || (a == 192 && b == 0) // 192.0.0.0/24, 192.0.2.0/24
        || (a == 198 && (b == 18 || b == 19)) // 198.18.0.0/15 benchmark
        || a >= 240 // 240.0.0.0/4 reserved
}

struct ValidatedWebhook {
    url: String,
    host: String,
    port: u16,
    ip: IpAddr,
}

async fn validate_webhook_url(raw: &str) -> Result<ValidatedWebhook, Error> {
    let url = raw.trim();
    let (rest, default_port) = if let Some(r) = url.strip_prefix("https://") {
        (r, 443u16)
    } else if let Some(r) = url.strip_prefix("http://") {
        (r, 80u16)
    } else {
        return Err(Error::invalid("webhook_url must start with http:// or https://"));
    };
    if rest.contains(['\\', '\r', '\n', ' ', '\t']) || rest.chars().any(char::is_control) {
        return Err(Error::invalid("webhook_url contains invalid characters"));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(Error::invalid("webhook_url has an invalid host"));
    }
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let Some((h, tail)) = stripped.split_once(']') else {
            return Err(Error::invalid("webhook_url has an unclosed IPv6 literal"));
        };
        let port = if let Some(p) = tail.strip_prefix(':') {
            p.parse::<u16>()
                .map_err(|_| Error::invalid("webhook_url has an invalid port"))?
        } else if tail.is_empty() {
            default_port
        } else {
            return Err(Error::invalid("webhook_url has an invalid authority"));
        };
        (h.to_string(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| Error::invalid("webhook_url has an invalid port"))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), default_port)
    };
    if port == 0 {
        return Err(Error::invalid("webhook_url has an invalid port"));
    }
    let host_norm = host.trim_end_matches('.');
    if host_norm.is_empty()
        || host_norm.eq_ignore_ascii_case("localhost")
        || host_norm.to_ascii_lowercase().ends_with(".local")
    {
        return Err(Error::invalid("webhook URL host is not allowed"));
    }

    // If literal IP, check directly; otherwise resolve DNS and verify every address.
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(Error::invalid("webhook URL host is not allowed"));
        }
        return Ok(ValidatedWebhook {
            url: url.to_string(),
            host,
            port,
            ip,
        });
    }

    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|_| Error::invalid("webhook URL host is not allowed"))?
        .collect();
    if addrs.is_empty() {
        return Err(Error::invalid("webhook URL host is not allowed"));
    }
    for addr in &addrs {
        if is_blocked_ip(addr.ip()) {
            return Err(Error::invalid("webhook URL host is not allowed"));
        }
    }
    Ok(ValidatedWebhook {
        url: url.to_string(),
        host,
        port,
        ip: addrs[0].ip(),
    })
}

async fn deliver_webhook(target: ValidatedWebhook, payload: Value) {
    let body = match serde_json::to_vec(&payload) {
        Ok(b) => b,
        Err(_) => return,
    };
    let resolve_arg = match target.ip {
        IpAddr::V6(v6) => format!("{}:{}:[{}]", target.host, target.port, v6),
        IpAddr::V4(v4) => format!("{}:{}:{}", target.host, target.port, v4),
    };
    let _ = tokio::task::spawn_blocking(move || {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = match Command::new("curl")
            .args([
                "-sS",
                "-X",
                "POST",
                "--proto",
                "=http,https",
                "--max-redirs",
                "0",
                "--connect-timeout",
                "5",
                "--max-time",
                "15",
                "--resolve",
                &resolve_arg,
                "-H",
                "Content-Type: application/json",
                "--data-binary",
                "@-",
                &target.url,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "webhook delivery failed to spawn curl");
                return;
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&body);
        }
        let _ = child.wait();
    })
    .await;
}

/// `POST /api/ytp/generate/batch`: submit multiple sentences and optionally
/// POST completion results to an SSRF-checked `webhook_url`.
pub async fn generate_batch(
    State(st): State<AppState>,
    me: CurrentUser,
    ApiJson(body): ApiJson<BatchBody>,
) -> ApiResult<Json<Value>> {
    if body.sentences.is_empty() || body.sentences.len() > MAX_BATCH_SIZE {
        return Err(Error::invalid(format!(
            "sentences must contain between 1 and {MAX_BATCH_SIZE} items"
        ))
        .into());
    }
    let webhook = match body.webhook_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(url) => Some(validate_webhook_url(url).await?),
        None => None,
    };

    let default_options = match body.options {
        None | Some(Value::Null) => json!({}),
        Some(v @ Value::Object(_)) => v,
        Some(_) => return Err(Error::invalid("options must be an object").into()),
    };
    let default_captions = body.captions.unwrap_or(true);

    let mut prepared = Vec::with_capacity(body.sentences.len());
    for item in body.sentences {
        let (raw_text, raw_voice, captions, raw_opts) = match item {
            BatchItem::Text(t) => (t, body.voice.clone(), default_captions, default_options.clone()),
            BatchItem::Spec {
                text,
                voice,
                captions,
                options,
            } => {
                let opts = match options {
                    None | Some(Value::Null) => default_options.clone(),
                    Some(v @ Value::Object(_)) => v,
                    Some(_) => return Err(Error::invalid("options must be an object").into()),
                };
                (
                    text,
                    voice.or_else(|| body.voice.clone()),
                    captions.unwrap_or(default_captions),
                    opts,
                )
            }
        };
        let text = check_text(&raw_text)?;
        check_options(&raw_opts)?;
        let voice = resolve_voice(&st, raw_voice.as_deref()).await?;
        prepared.push(NewJob {
            text,
            voice,
            captions,
            options: raw_opts,
        });
    }

    let mut job_ids = Vec::with_capacity(prepared.len());
    for spec in prepared {
        let rec = st.jobs.submit(&me, spec)?;
        job_ids.push(rec.id);
    }

    if let Some(target) = webhook {
        let st2 = st.clone();
        let ids = job_ids.clone();
        tokio::spawn(async move {
            let mut results = Vec::with_capacity(ids.len());
            for id in &ids {
                if let Some(rec) = st2
                    .jobs
                    .wait_for_finish(id, Duration::from_secs(600))
                    .await
                {
                    results.push(serde_json::to_value(&rec).unwrap_or_else(|_| json!({ "id": id })));
                }
            }
            deliver_webhook(target, json!({ "jobs": results })).await;
        });
    }

    Ok(Json(json!({ "job_ids": job_ids })))
}

/// Jobs are visible to their owner and to `jobs.view_all`; to anyone else
/// they do not exist. A token must carry some job-related permission.
fn visible(st: &AppState, me: &CurrentUser, id: &str) -> ApiResult<JobRecord> {
    let may = me.has(Permission::GenerateYtp)
        || me.has(Permission::GenerateYtpmv)
        || me.has(Permission::JobsViewAll);
    if !may {
        return Err(ApiError::forbidden("missing permission to see jobs"));
    }
    let rec = st.jobs.get(id).ok_or_else(ApiError::not_found)?;
    if rec.owner == me.user.id || me.has(Permission::JobsViewAll) {
        Ok(rec)
    } else {
        Err(ApiError::not_found())
    }
}

pub async fn get(
    State(st): State<AppState>,
    me: CurrentUser,
    ApiPath(id): ApiPath<String>,
) -> ApiResult<Json<JobRecord>> {
    Ok(Json(visible(&st, &me, &id)?))
}

/// Cancel an active job, or delete a finished one with its result.
pub async fn cancel(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath(id): ApiPath<String>,
) -> ApiResult<StatusCode> {
    let rec = visible(&st, &me, &id)?;
    let own = rec.owner == me.user.id;
    if !own && !me.has(Permission::JobsCancelAny) {
        return Err(ApiError::forbidden("only the owner can cancel this job"));
    }
    st.jobs.cancel(&id).ok_or_else(ApiError::not_found)?;
    if !own {
        st.auth
            .audit(
                Some(&me.user.username),
                "job.cancel",
                Some(&id),
                Some(json!({ "owner": rec.owner_name })),
                Some(&ip),
            )
            .await;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn result(
    State(st): State<AppState>,
    me: CurrentUser,
    ApiPath(id): ApiPath<String>,
    req: Request<Body>,
) -> ApiResult<Response> {
    let rec = visible(&st, &me, &id)?;
    if rec.state != JobState::Done {
        return Err(Error::conflict("the job has no result").into());
    }
    let path = st.jobs.result_path_of(&rec);
    if !path.is_file() {
        return Err(ApiError::not_found());
    }
    let ext = path
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("mp4")
        .to_string();
    let mime = match ext.as_str() {
        "gif" => "image/gif",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "mkv" => "video/x-matroska",
        _ => "video/mp4",
    };
    // `ServeFile` is infallible (tower-http 0.6 boxes its own I/O failures into a 500
    // response), so there is no service error left to convert into an `ApiError`.
    let res = match ServeFile::new(path).oneshot(req).await {
        Ok(res) => res,
        Err(never) => match never {},
    };
    let mut res = res.into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("inline; filename=\"ytp-{id}.{ext}\""))
            .unwrap_or_else(|_| HeaderValue::from_static("inline")),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=3600"));
    Ok(res)
}
