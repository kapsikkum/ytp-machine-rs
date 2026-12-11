//! Integration tests for backend API parity endpoints: YTP/Say, corpus &
//! splice editor additions, batch generation + SSRF webhook blocking,
//! queue/reload/admin settings, and synth/align bridges.

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use common::*;
use serde_json::json;
use ytp_media::{RenderError, RenderJob, Renderer};
use ytp_splice::{AudioProbe, NoAudio};

struct Quick;

impl Renderer for Quick {
    fn render(
        &self,
        job: &RenderJob,
        _: &dyn Fn(&str, usize, usize) -> bool,
    ) -> Result<(), RenderError> {
        std::fs::write(job.out, b"mp4").map_err(|e| RenderError::Failed(e.to_string()))
    }
    fn glitches(&self) -> Vec<String> {
        Vec::new()
    }
    fn audio(&self) -> &dyn AudioProbe {
        &NoAudio
    }
    fn check(&self) -> Result<String, String> {
        Ok("quick".into())
    }
}

async fn setup() -> (TestApp, Auth) {
    let t = TestApp::with_renderer(Arc::new(Quick), |c| c.job_workers = 2).await;
    let admin = t.setup_admin().await;
    let bundle = make_bundle(t.dir.path(), &[]).await;
    let r = t
        .install(&admin, &[("file", Some("fixture.tar.zst"), &bundle)])
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    (t, admin)
}

#[tokio::test]
async fn ytp_say_and_legacy_aliases_work() {
    let (t, admin) = setup().await;

    // Words & noises (corpus-scoped and legacy)
    let r = t.get("/api/corpora/fixture/words", &admin).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert!(r.body["words"]["hello"].as_u64().unwrap_or(0) >= 1);

    let r = t.get("/api/words?voice=fixture", &admin).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert!(r.body["words"]["hello"].as_u64().unwrap_or(0) >= 1);

    let r = t.get("/api/corpora/fixture/noises", &admin).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert!(r.body["noises"].is_object());

    let r = t.get("/api/noises?voice=fixture", &admin).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);

    // Suggest (corpus-scoped and legacy)
    let r = t
        .get("/api/corpora/fixture/suggest?context=hello&prefix=w&limit=5", &admin)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert!(r.body["continuations"].is_array());
    assert!(r.body["words"].is_array());

    let r = t
        .get("/api/suggest?voice=fixture&context=&prefix=h", &admin)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);

    // Clips for word & locate & rating & boundary
    let r = t.get("/api/corpora/fixture/clips-for/hello", &admin).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let clips = r.body["clips"].as_array().unwrap();
    assert!(!clips.is_empty());
    let clip_id = clips[0]["id"].as_i64().unwrap();

    let r = t.get("/api/clips/hello?voice=fixture", &admin).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);

    let r = t
        .get(&format!("/api/corpora/fixture/clips/{clip_id}/locate"), &admin)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["id"], clip_id);

    let r = t
        .call(
            axum::http::Method::PUT,
            &format!("/api/corpora/fixture/clips/{clip_id}/rating"),
            &admin,
            Some(json!({ "word": "hello", "score": 1 })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);

    let r = t
        .post(
            "/api/corpora/fixture/rate",
            &admin,
            json!({ "word": "hello", "clips": [clip_id], "rating": -1 }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);

    let r = t
        .post(
            "/api/corpora/fixture/boundary",
            &admin,
            json!({ "clip_id": clip_id, "fault": "starts early", "word": "hello" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["total"], 1);

    // Corpus settings & legacy splice-mode / max-units
    let r = t
        .post(
            "/api/corpora/fixture/settings",
            &admin,
            json!({ "splice_mode": "loose", "max_units": 9 }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["splice_mode"], "loose");
    assert_eq!(r.body["max_units"], 9);

    let r = t.get("/api/splice-mode?voice=fixture", &admin).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["splice_mode"], "loose");

    let r = t.get("/api/max-units?voice=fixture", &admin).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["max_units"], 9);
}

#[tokio::test]
async fn export_pronunciations_splice_and_admin_endpoints_work() {
    let (t, admin) = setup().await;

    // Export corpus bundle (.tar.zst)
    let r = t.get("/api/corpora/fixture/export", &admin).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.headers.get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/zstd")
    );

    // Pronunciations try / save / delete
    let r = t
        .post(
            "/api/corpora/fixture/pronunciations/blorb/try",
            &admin,
            json!({ "value": "B L AO R B" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["word"], "blorb");

    let r = t
        .call(
            axum::http::Method::PUT,
            "/api/corpora/fixture/pronunciations/blorb",
            &admin,
            Some(json!({ "value": "B L AO R B", "scope": "voice" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["scope"], "voice");

    // Enriched splice lookup shows pron + exact
    let r = t
        .get("/api/corpora/fixture/splice/lookup?word=blorb&mode=strict", &admin)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["known"], true);
    assert_eq!(r.body["pron"]["scope"], "voice");

    // Splice sources & piece
    let r = t
        .get("/api/corpora/fixture/splice/sources?phones=HH,EH&limit=10", &admin)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert!(r.body["sources"].is_array());

    let r = t
        .post(
            "/api/corpora/fixture/splice/piece",
            &admin,
            json!({ "phones": ["HH", "EH"], "source": "hello", "render": false }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert!(r.body["start"].is_number());
    assert!(r.body["end"].is_number());

    // Delete pronunciation
    let r = t
        .call(
            axum::http::Method::DELETE,
            "/api/corpora/fixture/pronunciations/blorb?scope=voice",
            &admin,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);

    // Queue, reload, admin settings
    let r = t.get("/api/queue", &admin).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert!(r.body["workers"].as_u64().unwrap_or(0) >= 1);

    let r = t.post("/api/reload", &admin, json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);

    let r = t.get("/api/admin/settings", &admin).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);

    let r = t
        .call(
            axum::http::Method::PATCH,
            "/api/admin/settings",
            &admin,
            Some(json!({ "encode_workers": 4, "clip_cache_mb": 256 })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["encode_workers"], 4);
    assert_eq!(r.body["clip_cache_mb"], 256);

    // Synth info & 503 when YTP_SYNTH_CMD unset; align status & 503
    let r = t.get("/api/synth/info?voice=fixture", &admin).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["corpus"], "fixture");

    let r = t
        .post("/api/synth/generate", &admin, json!({ "text": "hello", "voice": "fixture" }))
        .await;
    assert!(
        matches!(r.status, StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE),
        "unexpected status {}: {:?}",
        r.status,
        r.body
    );

    let sources = t.get("/api/corpora/fixture/sources", &admin).await;
    let sid = sources.body[0]["id"].as_i64().unwrap();
    let r = t
        .get(&format!("/api/corpora/fixture/sources/{sid}/align"), &admin)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);

    let r = t
        .post(
            &format!("/api/corpora/fixture/sources/{sid}/align"),
            &admin,
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{:?}", r.body);
}

#[tokio::test]
async fn wait_sync_generate_and_batch_ssrf_protection() {
    let (t, admin) = setup().await;

    // Sync wait=1 returns finished JobRecord
    let r = t
        .post(
            "/api/ytp/generate?wait=1&timeout=10",
            &admin,
            json!({ "text": "hello world", "voice": "fixture" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["state"], "done", "{:?}", r.body);
    assert!(r.body["job_id"].is_string());

    // Batch generate without webhook succeeds
    let r = t
        .post(
            "/api/ytp/generate/batch",
            &admin,
            json!({ "sentences": ["hello", "world"], "voice": "fixture" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["job_ids"].as_array().unwrap().len(), 2);

    // Batch generate with private/loopback/link-local webhook_url is rejected (422)
    for bad_url in [
        "http://127.0.0.1:9999/hook",
        "http://localhost:8080/hook",
        "http://10.0.0.1/hook",
        "http://169.254.169.254/latest/meta-data/",
        "http://[::1]/hook",
        "file:///etc/passwd",
    ] {
        let r = t
            .post(
                "/api/ytp/generate/batch",
                &admin,
                json!({
                    "sentences": ["hello"],
                    "voice": "fixture",
                    "webhook_url": bad_url,
                }),
            )
            .await;
        assert_eq!(
            r.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "expected SSRF block for {bad_url}, got {:?}",
            r.body
        );
    }
}
