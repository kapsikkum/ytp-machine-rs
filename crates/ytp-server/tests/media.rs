//! `/api/media`: uploads are private to the user who made them, the renderer
//! only ever looks inside the project owner's directory, and the listing
//! reports how many stored projects mention an asset. Skipped when ffmpeg is
//! not on PATH (or YTP_FFMPEG), like the render tests.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use axum::body::Body;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use common::{multipart, with_auth, Auth, TestApp};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

fn ffmpeg() -> PathBuf {
    std::env::var("YTP_FFMPEG").map(PathBuf::from).unwrap_or_else(|_| "ffmpeg".into())
}

fn have_ffmpeg() -> bool {
    Command::new(ffmpeg())
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A tiny real mp4 (0.4 s, 64x36, h264 + aac) for ffprobe to read.
fn make_mp4(dir: &Path) -> Vec<u8> {
    let path = dir.join("clip.mp4");
    let ok = Command::new(ffmpeg())
        .args(["-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("color=c=red:s=64x36:r=25:d=0.4")
        .args(["-f", "lavfi", "-i", "anullsrc=r=44100:cl=stereo"])
        .args(["-t", "0.4", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "ffmpeg could not make the fixture clip");
    std::fs::read(&path).unwrap()
}

/// Upload one file and answer the parsed response.
async fn upload(t: &TestApp, auth: &Auth, filename: &str, bytes: &[u8]) -> common::Resp {
    let (ct, body) = multipart(&[("file", Some(filename), bytes)]);
    let req = with_auth(
        Request::builder()
            .method(Method::POST)
            .uri("/api/media")
            .header(header::CONTENT_TYPE, ct),
        auth,
    )
    .body(Body::from(body))
    .unwrap();
    t.send(req).await
}

/// One video track holding a single `media` clip that names `asset`.
fn media_project(name: &str, asset: &str) -> Value {
    json!({
        "version": 1,
        "name": name,
        "corpus": "",
        "fps": 25,
        "width": 480,
        "height": 270,
        "captions": false,
        "tracks": [{
            "id": "v1",
            "kind": "video",
            "name": "Video 1",
            "mute": false,
            "solo": false,
            "volume": 1.0,
            "generated": false,
            "clips": [{
                "id": "m1",
                "start": 0.0,
                "duration": 0.4,
                "source": { "type": "media", "asset": asset, "in": 0.0, "out": 0.4 },
                "effects": []
            }]
        }]
    })
}

#[tokio::test]
async fn an_upload_is_stored_with_its_ffprobe_reading_and_counts_references() {
    if !have_ffmpeg() {
        return;
    }
    let t = TestApp::new().await;
    let admin = t.setup_admin().await;
    let me = t.get("/api/auth/state", &admin).await;
    let owner = me.body["user"]["id"].as_i64().unwrap();

    let bytes = make_mp4(t.dir.path());
    let r = upload(&t, &admin, "clip.mp4", &bytes).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let id = r.body["id"].as_str().unwrap().to_string();
    assert_eq!(id.len(), 12, "an asset id looks like a MIDI file's: {id}");
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(r.body["ext"], "mp4");
    assert_eq!(r.body["kind"], "video");
    assert_eq!(r.body["name"], "clip");
    assert_eq!(r.body["bytes"], bytes.len());
    assert_eq!(r.body["referenced_by"], 0);
    // ffprobe's reading, stored rather than guessed.
    assert_eq!(r.body["width"], 64);
    assert_eq!(r.body["height"], 36);
    let duration = r.body["duration"].as_f64().expect("a duration");
    assert!((duration - 0.4).abs() < 0.1, "duration {duration}");
    assert!(r.body["video_codec"].as_str().is_some_and(|c| c.contains("264")), "{:?}", r.body["video_codec"]);
    assert_eq!(r.body["audio_codec"], "aac");

    // The file and its sidecar are where the docs say they are.
    let dir = t.st.config.data_dir.join("media").join(owner.to_string());
    let file = dir.join(format!("{id}.mp4"));
    let sidecar = dir.join(format!("{id}.json"));
    assert!(file.is_file(), "{}", file.display());
    assert!(sidecar.is_file(), "{}", sidecar.display());
    let stored: Value = serde_json::from_slice(&std::fs::read(&sidecar).unwrap()).unwrap();
    assert_eq!(stored["id"], id);

    let list = t.get("/api/media", &admin).await;
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(list.body.as_array().unwrap().len(), 1);

    // A stored project that names the asset moves the count.
    let created = t
        .post("/api/projects", &admin, json!({ "project": media_project("media", &id) }))
        .await;
    assert_eq!(created.status, StatusCode::OK, "{:?}", created.body);
    let list = t.get("/api/media", &admin).await;
    assert_eq!(list.body[0]["referenced_by"], 1);

    // Deleting removes both files and says how many projects now dangle.
    let del = t
        .call(Method::DELETE, &format!("/api/media/{id}"), &admin, None)
        .await;
    assert_eq!(del.status, StatusCode::NO_CONTENT, "{:?}", del.body);
    assert_eq!(del.headers.get("x-media-referenced-by").unwrap(), "1");
    assert!(!file.exists() && !sidecar.exists());
    assert_eq!(t.get("/api/media", &admin).await.body, json!([]));
    assert_eq!(
        t.call(Method::DELETE, "/api/media/deadbeef1234", &admin, None).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn another_users_asset_is_invisible_and_unplayable() {
    if !have_ffmpeg() {
        return;
    }
    let t = TestApp::new().await;
    let admin = t.setup_admin().await;
    let bytes = make_mp4(t.dir.path());
    let r = upload(&t, &admin, "mine.mp4", &bytes).await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let id = r.body["id"].as_str().unwrap().to_string();

    // An editor holds media.install, so this is isolation, not a permission miss.
    let bob = t.create_user(&admin, "bob", &["editor"]).await;
    assert_eq!(t.get("/api/media", &bob).await.body, json!([]));
    assert_eq!(
        t.get("/api/media?all=1", &bob).await.status,
        StatusCode::FORBIDDEN,
        "only an admin lists everyone's media"
    );
    assert_eq!(
        t.call(Method::DELETE, &format!("/api/media/{id}"), &bob, None).await.status,
        StatusCode::NOT_FOUND,
        "somebody else's asset does not exist for bob"
    );

    // Naming admin's asset in bob's own project must be refused at render time.
    let created = t
        .post("/api/projects", &bob, json!({ "project": media_project("borrowed", &id) }))
        .await;
    assert_eq!(created.status, StatusCode::OK, "{:?}", created.body);
    let pid = created.body["id"].as_i64().unwrap();

    // The owner renders the very same window FIRST, so a cache entry exists: the
    // preview key must not let bob reach it (it hashes the owner).
    let mine = t
        .post("/api/projects", &admin, json!({ "project": media_project("mine", &id) }))
        .await;
    assert_eq!(mine.status, StatusCode::OK, "{:?}", mine.body);
    let my_pid = mine.body["id"].as_i64().unwrap();
    let preview = t
        .post("/api/preview", &admin, json!({ "project_id": my_pid, "start": 0.0, "duration": 0.4 }))
        .await;
    assert_eq!(preview.status, StatusCode::OK, "{:?}", preview.body);
    assert_eq!(
        preview.headers.get(header::CONTENT_TYPE).unwrap(),
        "video/mp4",
        "the owner's media clip renders"
    );

    let preview = t
        .post("/api/preview", &bob, json!({ "project_id": pid, "start": 0.0, "duration": 0.4 }))
        .await;
    assert_eq!(preview.status, StatusCode::UNPROCESSABLE_ENTITY, "{:?}", preview.body);
    assert!(
        preview.body["message"]
            .as_str()
            .unwrap_or("")
            .contains("is not in this project owner's media library"),
        "{:?}",
        preview.body
    );

    // The owner's asset is still listed for the owner.
    assert_eq!(t.get("/api/media", &admin).await.body.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn only_the_accepted_types_and_real_streams_get_in() {
    if !have_ffmpeg() {
        return;
    }
    let t = TestApp::new().await;
    let admin = t.setup_admin().await;

    let notes = upload(&t, &admin, "notes.txt", b"just words").await;
    assert_eq!(notes.status, StatusCode::UNPROCESSABLE_ENTITY, "{:?}", notes.body);
    assert!(
        notes.body["message"].as_str().unwrap_or("").contains("not accepted"),
        "{:?}",
        notes.body
    );

    // Accepted extension, but no stream ffprobe can decode.
    let fake = upload(&t, &admin, "fake.mp4", b"not really a video").await;
    assert_eq!(fake.status, StatusCode::UNPROCESSABLE_ENTITY, "{:?}", fake.body);
    assert!(
        fake.body["message"].as_str().unwrap_or("").contains("no audio or video stream"),
        "{:?}",
        fake.body
    );

    let empty = upload(&t, &admin, "empty.mp4", b"").await;
    assert_eq!(empty.status, StatusCode::UNPROCESSABLE_ENTITY, "{:?}", empty.body);

    // A creator does not hold media.install at all.
    let creator = t.create_user(&admin, "cara", &["creator"]).await;
    let denied = upload(&t, &creator, "clip.mp4", b"whatever").await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN, "{:?}", denied.body);
    assert_eq!(t.get("/api/media", &creator).await.status, StatusCode::FORBIDDEN);

    // Nothing half-written survives a refusal.
    let dir = t.st.config.data_dir.join("media");
    let leftovers = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("upload-"))
                .count()
        })
        .unwrap_or(0);
    assert_eq!(leftovers, 0, "a refused upload left a spool file behind");
}

fn make_png(dir: &Path) -> Vec<u8> {
    let path = dir.join("still.png");
    let ok = Command::new(ffmpeg())
        .args(["-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("color=c=blue:s=16x16:d=0.1")
        .args(["-frames:v", "1"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "ffmpeg could not make the fixture png");
    std::fs::read(&path).unwrap()
}

fn make_wav(dir: &Path) -> Vec<u8> {
    let path = dir.join("tone.wav");
    let ok = Command::new(ffmpeg())
        .args(["-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("anullsrc=r=44100:cl=mono")
        .args(["-t", "0.1"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "ffmpeg could not make the fixture wav");
    std::fs::read(&path).unwrap()
}

async fn get_bytes(t: &TestApp, uri: &str, auth: &Auth) -> (StatusCode, HeaderMap, Vec<u8>) {
    let req = with_auth(Request::builder().method(Method::GET).uri(uri), auth)
        .body(Body::empty())
        .unwrap();
    let res = t.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, bytes)
}

async fn role_with_media_quota(
    t: &TestApp,
    admin: &Auth,
    role_name: &str,
    user_name: &str,
    max_media_bytes: u64,
) -> Auth {
    let r = t
        .post(
            "/api/admin/roles",
            admin,
            json!({
                "name": role_name,
                "permissions": ["media.install"],
                "quota": {
                    "max_concurrent_jobs": 1,
                    "max_render_seconds": 60,
                    "max_height": 720,
                    "requests_per_minute": 60,
                    "max_media_bytes": max_media_bytes
                }
            }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    t.create_user(admin, user_name, &[role_name]).await
}

#[tokio::test]
async fn media_storage_quota_is_enforced_and_freed_on_delete() {
    if !have_ffmpeg() {
        return;
    }
    let t = TestApp::new().await;
    let admin = t.setup_admin().await;

    let bytes = make_mp4(t.dir.path());
    let quota_bytes = (bytes.len() + bytes.len() / 2) as u64;
    let alice = role_with_media_quota(&t, &admin, "capped", "alice", quota_bytes).await;

    let first = upload(&t, &alice, "clip1.mp4", &bytes).await;
    assert_eq!(first.status, StatusCode::OK, "{:?}", first.body);
    let first_id = first.body["id"].as_str().unwrap().to_string();

    let list = t.get("/api/media", &alice).await;
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(
        list.headers.get("x-media-used-bytes").unwrap().to_str().unwrap(),
        bytes.len().to_string()
    );
    assert_eq!(
        list.headers.get("x-media-quota-bytes").unwrap().to_str().unwrap(),
        quota_bytes.to_string()
    );

    let second = upload(&t, &alice, "clip2.mp4", &bytes).await;
    assert_eq!(second.status, StatusCode::PAYLOAD_TOO_LARGE, "{:?}", second.body);
    assert_eq!(second.code(), "quota_exceeded");

    let del = t
        .call(Method::DELETE, &format!("/api/media/{first_id}"), &alice, None)
        .await;
    assert_eq!(del.status, StatusCode::NO_CONTENT, "{:?}", del.body);

    let retry = upload(&t, &alice, "clip3.mp4", &bytes).await;
    assert_eq!(retry.status, StatusCode::OK, "{:?}", retry.body);

    let zero_user = role_with_media_quota(&t, &admin, "no-media-space", "zoe", 0).await;
    let denied = upload(&t, &zero_user, "clip.mp4", &bytes).await;
    assert_eq!(denied.status, StatusCode::PAYLOAD_TOO_LARGE, "{:?}", denied.body);
    assert_eq!(denied.code(), "quota_exceeded");
}

#[tokio::test]
async fn media_thumbnails_are_generated_cached_and_owner_isolated() {
    if !have_ffmpeg() {
        return;
    }
    let t = TestApp::new().await;
    let admin = t.setup_admin().await;
    let me = t.get("/api/auth/state", &admin).await;
    let owner = me.body["user"]["id"].as_i64().unwrap();

    let mp4 = make_mp4(t.dir.path());
    let png = make_png(t.dir.path());
    let wav = make_wav(t.dir.path());

    let mp4_up = upload(&t, &admin, "clip.mp4", &mp4).await;
    assert_eq!(mp4_up.status, StatusCode::OK, "{:?}", mp4_up.body);
    let mp4_id = mp4_up.body["id"].as_str().unwrap().to_string();

    let png_up = upload(&t, &admin, "still.png", &png).await;
    assert_eq!(png_up.status, StatusCode::OK, "{:?}", png_up.body);
    let png_id = png_up.body["id"].as_str().unwrap().to_string();

    let wav_up = upload(&t, &admin, "tone.wav", &wav).await;
    assert_eq!(wav_up.status, StatusCode::OK, "{:?}", wav_up.body);
    let wav_id = wav_up.body["id"].as_str().unwrap().to_string();

    let thumbs_dir = t
        .st
        .config
        .data_dir
        .join("media")
        .join(owner.to_string())
        .join(".thumbs");

    for id in [&mp4_id, &png_id] {
        let (status, headers, body) = get_bytes(&t, &format!("/api/media/{id}/thumb"), &admin).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), "image/jpeg");
        assert!(
            headers
                .get(header::CACHE_CONTROL)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("private"),
            "{:?}",
            headers.get(header::CACHE_CONTROL)
        );
        assert!(body.starts_with(&[0xFF, 0xD8]), "expected JPEG magic bytes");
        assert!(thumbs_dir.join(format!("{id}.jpg")).is_file());
    }

    let (wav_status, _, _) = get_bytes(&t, &format!("/api/media/{wav_id}/thumb"), &admin).await;
    assert_eq!(wav_status, StatusCode::NOT_FOUND);

    let bob = t.create_user(&admin, "bob", &["editor"]).await;
    let (bob_status, _, _) = get_bytes(&t, &format!("/api/media/{mp4_id}/thumb"), &bob).await;
    assert_eq!(bob_status, StatusCode::NOT_FOUND);

    let del = t
        .call(Method::DELETE, &format!("/api/media/{mp4_id}"), &admin, None)
        .await;
    assert_eq!(del.status, StatusCode::NO_CONTENT, "{:?}", del.body);
    assert!(!thumbs_dir.join(format!("{mp4_id}.jpg")).exists());
}
