use axum::extract::State;
use axum::Json;
use serde_json::{json, Value};

use crate::auth::{ClientIp, CurrentUser};
use crate::error::{ApiError, ApiResult};
use crate::AppState;

pub async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }))
}

/// `GET /api/queue`: active, waiting, and retained finished job counts.
pub async fn queue(State(st): State<AppState>, _user: CurrentUser) -> ApiResult<Json<Value>> {
    let (running, queued) = st.jobs.counts();
    let completed = st.jobs.completed_count();
    Ok(Json(json!({
        "queued": queued,
        "running": running,
        "completed": completed,
        "workers": st.jobs.workers,
    })))
}

/// `POST /api/reload`: evict cached corpus pools, waveform slices, media sidecars, and clip cache files.
pub async fn reload(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
) -> ApiResult<Json<Value>> {
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || st2.reload_caches())
        .await
        .map_err(ytp_core::Error::internal)?;
    st.auth
        .audit(
            Some(&me.user.username),
            "admin.reload",
            None,
            None,
            Some(&ip),
        )
        .await;
    Ok(Json(json!({ "status": "ok" })))
}

/// Placeholder for later phases. Takes `CurrentUser` so it can only ever be
/// mounted behind an authenticating guard.
pub async fn not_implemented(_user: CurrentUser) -> ApiError {
    ApiError::not_implemented()
}
