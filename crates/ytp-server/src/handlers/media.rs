//! `/api/media`: a user's private uploads. The file itself lives under
//! `<data>/media/<owner>/<id>.<ext>` with its ffprobe sidecar (see
//! [`crate::media`]); these handlers spool the multipart upload, validate it
//! with ffprobe and answer with the asset and its reference count.

use std::path::PathBuf;

use axum::body::{Body, Bytes};
use axum::extract::multipart::MultipartError;
use axum::extract::{FromRequest, Multipart, OptionalFromRequest, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use ytp_auth::role::ADMIN;
use ytp_auth::Permission;
use ytp_core::{Error, JobState};

use crate::auth::{ClientIp, CurrentUser};
use crate::error::{ApiError, ApiJson, ApiPath, ApiQuery, ApiResult};
use crate::media::{Asset, Kind, Listed, Meter, MAX_MEDIA_BYTES};
use crate::AppState;

/// Removes the spooled upload however the request ends.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Whether the caller holds the `admin` role (admins see and delete every
/// user's assets; everybody else only their own).
fn is_admin(me: &CurrentUser) -> bool {
    me.user.roles.iter().any(|r| r == ADMIN)
}

/// A multipart failure: over the body limit is 413, anything else 400.
fn field_error(e: MultipartError) -> ApiError {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            format!("the upload is over the {} MB limit", MAX_MEDIA_BYTES >> 20),
        )
    } else {
        ApiError::bad_request(e.body_text())
    }
}

fn fmt_bytes(b: u64) -> String {
    if b >= (1 << 20) {
        format!("{:.1} MB", b as f64 / (1u64 << 20) as f64)
    } else if b >= (1 << 10) {
        format!("{} KB", b >> 10)
    } else {
        format!("{b} B")
    }
}

fn quota_exceeded(used: u64, limit: u64) -> ApiError {
    let msg = if limit == 0 {
        "media storage is disabled for your role (0 KB quota)".to_string()
    } else {
        format!(
            "media storage quota exceeded ({} used of {} limit)",
            fmt_bytes(used),
            fmt_bytes(limit)
        )
    };
    ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "quota_exceeded", msg)
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    /// `all=1`: every user's assets (admins only).
    #[serde(default)]
    pub all: Option<String>,
}

/// `GET /api/media`: your assets, newest first, each with how many stored
/// projects mention it. Admins may pass `?all=1`.
pub async fn list(
    State(st): State<AppState>,
    me: CurrentUser,
    ApiQuery(q): ApiQuery<ListQuery>,
) -> ApiResult<Response> {
    let all = matches!(q.all.as_deref(), Some("1" | "true" | "yes" | "on"));
    let assets = if all {
        if !is_admin(&me) {
            return Err(ApiError::forbidden("only an admin can list everyone's media"));
        }
        st.media.list_all()
    } else {
        st.media.list(me.user.id)
    };
    let used_bytes = assets.iter().map(|a| a.bytes).fold(0u64, u64::saturating_add);
    let ids: Vec<String> = assets.iter().map(|a| a.id.clone()).collect();
    let counts = st.auth.project_asset_counts(&ids).await?;
    let out: Vec<Listed> = assets
        .into_iter()
        .map(|asset| Listed {
            referenced_by: counts.get(&asset.id).copied().unwrap_or(0),
            asset,
        })
        .collect();
    let mut res = Json(out).into_response();
    if !all {
        if let Ok(v) = HeaderValue::from_str(&used_bytes.to_string()) {
            res.headers_mut()
                .insert(header::HeaderName::from_static("x-media-used-bytes"), v);
        }
        if let Ok(v) = HeaderValue::from_str(&me.quota.max_media_bytes.to_string()) {
            res.headers_mut()
                .insert(header::HeaderName::from_static("x-media-quota-bytes"), v);
        }
    }
    Ok(res)
}

enum InstallOutcome {
    Installed(Asset),
    QuotaExceeded { used: u64, limit: u64 },
}

/// `POST /api/media`: multipart `file` (required) and optional `name`
/// (defaults to the file's stem). Over 200 MB or over the role's media quota
/// is 413; a type outside the allow-list, or a file ffprobe finds no stream in,
/// is 422.
pub async fn upload(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    mut form: Multipart,
) -> ApiResult<Json<Listed>> {
    let quota = me.quota.max_media_bytes;
    let used = st.media.owner_bytes(me.user.id);
    if quota == 0 || used >= quota {
        return Err(quota_exceeded(used, quota));
    }

    let tmp = TempFile(st.media.upload_path());
    let mut filename: Option<String> = None;
    let mut name: Option<String> = None;

    while let Some(mut field) = form.next_field().await.map_err(field_error)? {
        match field.name() {
            Some("file") => {
                if filename.is_some() {
                    return Err(ApiError::bad_request("only one file per upload"));
                }
                filename = Some(field.file_name().unwrap_or("upload").to_string());
                let mut out = tokio::fs::File::create(&tmp.0).await.map_err(Error::from)?;
                let mut meter = Meter::new(MAX_MEDIA_BYTES);
                while let Some(chunk) = field.chunk().await.map_err(field_error)? {
                    if let Err(e) = meter.add(chunk.len()) {
                        return Err(ApiError::new(
                            StatusCode::PAYLOAD_TOO_LARGE,
                            "too_large",
                            e.to_string(),
                        ));
                    }
                    if used.saturating_add(meter.size() as u64) > quota {
                        return Err(quota_exceeded(used, quota));
                    }
                    out.write_all(&chunk).await.map_err(Error::from)?;
                }
                out.flush().await.map_err(Error::from)?;
            }
            Some("name") => name = Some(field.text().await.map_err(field_error)?),
            _ => {}
        }
    }
    let Some(filename) = filename else {
        return Err(ApiError::bad_request("missing `file` field"));
    };

    // ffprobe runs a subprocess and the file is moved into place: off the
    // async runtime, like a render.
    let st2 = st.clone();
    let owner = me.user.id;
    let spool = tmp.0.clone();
    let (name, filename2) = (name.clone(), filename.clone());
    let outcome = tokio::task::spawn_blocking(move || -> ytp_core::Result<InstallOutcome> {
        let now_used = st2.media.owner_bytes(owner);
        let bytes = std::fs::metadata(&spool).map_or(0, |m| m.len());
        if quota == 0 || now_used.saturating_add(bytes) > quota {
            return Ok(InstallOutcome::QuotaExceeded {
                used: now_used,
                limit: quota,
            });
        }
        let asset = st2.media.install(owner, &spool, &filename2, name.as_deref(), &st2.encoder)?;
        Ok(InstallOutcome::Installed(asset))
    })
    .await
    .map_err(Error::internal)??;
    drop(tmp);

    let asset = match outcome {
        InstallOutcome::Installed(asset) => asset,
        InstallOutcome::QuotaExceeded { used, limit } => {
            return Err(quota_exceeded(used, limit));
        }
    };

    st.auth
        .audit(
            Some(&me.user.username),
            "media.install",
            Some(&asset.id),
            Some(json!({
                "file": filename,
                "name": asset.name,
                "ext": asset.ext,
                "kind": asset.kind.as_str(),
                "bytes": asset.bytes,
                "duration": asset.duration,
            })),
            Some(&ip),
        )
        .await;
    Ok(Json(Listed {
        asset,
        referenced_by: 0,
    }))
}

impl<S: Send + Sync, T: DeserializeOwned> OptionalFromRequest<S> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Option<Self>, Self::Rejection> {
        let (parts, body) = req.into_parts();
        let bytes = Bytes::from_request(Request::from_parts(parts.clone(), body), state)
            .await
            .map_err(|e| ApiError::bad_request(e.body_text()))?;
        if bytes.is_empty() {
            return Ok(None);
        }
        let req = Request::from_parts(parts, Body::from(bytes));
        <Self as FromRequest<S>>::from_request(req, state)
            .await
            .map(Some)
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct FromJobBody {
    #[serde(default)]
    pub name: Option<String>,
}

fn sanitize_job_filename(raw: Option<&str>, job_id: &str, ext: &str) -> (String, Option<String>) {
    let clean = raw
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\')
        .collect::<String>()
        .trim()
        .trim_start_matches('.')
        .to_string();
    if clean.is_empty() {
        return (format!("{job_id}.{ext}"), None);
    }
    let suffix = format!(".{ext}");
    let filename = if clean.to_lowercase().ends_with(&suffix) {
        clean.clone()
    } else {
        format!("{clean}.{ext}")
    };
    (filename, Some(clean))
}

/// `POST /api/media/from-job/:job_id`: import a finished render job's output
/// directly into the caller's media library.
pub async fn from_job(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath(job_id): ApiPath<String>,
    body: Option<ApiJson<FromJobBody>>,
) -> ApiResult<(StatusCode, Json<Asset>)> {
    let rec = st.jobs.get(&job_id).ok_or_else(ApiError::not_found)?;
    if rec.owner != me.user.id && !me.has(Permission::JobsViewAll) {
        return Err(ApiError::not_found());
    }
    if rec.state != JobState::Done {
        return Err(Error::conflict("the job has no finished output").into());
    }
    let src_path = st.jobs.result_path_of(&rec);
    if !src_path.is_file() {
        return Err(ApiError::not_found());
    }

    let src_ext = src_path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| "mp4".to_string());
    let raw_name = body.and_then(|ApiJson(b)| b.name);
    let (filename, display_name) = sanitize_job_filename(raw_name.as_deref(), &job_id, &src_ext);

    let src_bytes = tokio::fs::metadata(&src_path).await.map_err(Error::from)?.len();
    if src_bytes > MAX_MEDIA_BYTES as u64 {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            format!("the file is over the {} MB limit", MAX_MEDIA_BYTES >> 20),
        ));
    }
    let quota = me.quota.max_media_bytes;
    let used = st.media.owner_bytes(me.user.id);
    if quota == 0 || used.saturating_add(src_bytes) > quota {
        return Err(quota_exceeded(used, quota));
    }

    let st2 = st.clone();
    let owner = me.user.id;
    let filename2 = filename.clone();
    let ffmpeg = st
        .config
        .ffmpeg
        .clone()
        .unwrap_or_else(|| PathBuf::from("ffmpeg"));
    let outcome = tokio::task::spawn_blocking(move || -> ytp_core::Result<InstallOutcome> {
        let now_used = st2.media.owner_bytes(owner);
        let bytes = std::fs::metadata(&src_path).map_err(Error::from)?.len();
        if quota == 0 || now_used.saturating_add(bytes) > quota {
            return Ok(InstallOutcome::QuotaExceeded {
                used: now_used,
                limit: quota,
            });
        }
        let asset = st2.media.install_from_path(
            owner,
            &src_path,
            &filename2,
            display_name.as_deref(),
            &st2.encoder,
        )?;
        if asset.kind != Kind::Audio {
            let _ = st2.media.ensure_thumbnail(owner, &asset.id, &ffmpeg);
        }
        Ok(InstallOutcome::Installed(asset))
    })
    .await
    .map_err(Error::internal)??;

    let asset = match outcome {
        InstallOutcome::Installed(asset) => asset,
        InstallOutcome::QuotaExceeded { used, limit } => {
            return Err(quota_exceeded(used, limit));
        }
    };

    st.auth
        .audit(
            Some(&me.user.username),
            "media.install",
            Some(&asset.id),
            Some(json!({
                "job_id": job_id,
                "file": filename,
                "name": asset.name,
                "ext": asset.ext,
                "kind": asset.kind.as_str(),
                "bytes": asset.bytes,
                "duration": asset.duration,
            })),
            Some(&ip),
        )
        .await;
    Ok((StatusCode::CREATED, Json(asset)))
}

/// `DELETE /api/media/:id`: your own asset (admins: anyone's). Unknown or
/// somebody else's is 404. A file a stored project still mentions is removed
/// too — like deleting a corpus, which also does not stop at references — and
/// the answer says how many projects now dangle in `X-Media-Referenced-By`.
pub async fn delete(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath(id): ApiPath<String>,
) -> ApiResult<Response> {
    let found = if is_admin(&me) {
        st.media.find_any(&id)
    } else {
        st.media.get(me.user.id, &id).map(|a| (me.user.id, a))
    };
    let Some((owner, _)) = found else {
        return Err(ApiError::not_found());
    };
    let ids = vec![id.clone()];
    let counts = st.auth.project_asset_counts(&ids).await?;
    let referenced_by = counts.get(&id).copied().unwrap_or(0);
    let asset = st.media.delete(owner, &id)?;

    st.auth
        .audit(
            Some(&me.user.username),
            "media.delete",
            Some(&asset.id),
            Some(json!({
                "owner": owner,
                "ext": asset.ext,
                "bytes": asset.bytes,
                "referenced_by": referenced_by,
            })),
            Some(&ip),
        )
        .await;

    let mut res = StatusCode::NO_CONTENT.into_response();
    if let Ok(v) = HeaderValue::from_str(&referenced_by.to_string()) {
        res.headers_mut()
            .insert(header::HeaderName::from_static("x-media-referenced-by"), v);
    }
    Ok(res)
}

/// `GET /api/media/:id/thumb`: cached JPEG thumbnail (max 320px) for a video
/// or image asset. Audio assets and unknown/other-user assets return 404.
pub async fn thumb(
    State(st): State<AppState>,
    me: CurrentUser,
    ApiPath(id): ApiPath<String>,
) -> ApiResult<Response> {
    if !crate::media::valid_id(&id) {
        return Err(ApiError::not_found());
    }
    let found = if is_admin(&me) {
        st.media.find_any(&id)
    } else {
        st.media.get(me.user.id, &id).map(|a| (me.user.id, a))
    };
    let Some((owner, asset)) = found else {
        return Err(ApiError::not_found());
    };
    if asset.kind == Kind::Audio {
        return Err(ApiError::not_found());
    }
    let ffmpeg = st
        .config
        .ffmpeg
        .clone()
        .unwrap_or_else(|| PathBuf::from("ffmpeg"));
    let st2 = st.clone();
    let thumb_path =
        tokio::task::spawn_blocking(move || st2.media.ensure_thumbnail(owner, &id, &ffmpeg))
            .await
            .map_err(Error::internal)??;
    let bytes = tokio::fs::read(&thumb_path).await.map_err(Error::from)?;
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, "private, max-age=3600"),
        ],
        bytes,
    )
        .into_response())
}
