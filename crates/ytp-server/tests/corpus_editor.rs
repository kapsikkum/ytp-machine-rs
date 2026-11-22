mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use common::*;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode};
use sqlx::{ConnectOptions, Connection};
use tar::EntryType;
use tower::ServiceExt;

fn ffmpeg() -> PathBuf {
    std::env::var("YTP_FFMPEG")
        .map(PathBuf::from)
        .unwrap_or_else(|_| "ffmpeg".into())
}

fn have_ffmpeg() -> bool {
    Command::new(ffmpeg())
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn make_av_mp4(dir: &Path) -> Vec<u8> {
    let path = dir.join("av.mp4");
    let ok = Command::new(ffmpeg())
        .args(["-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("color=c=blue:s=64x36:r=25:d=0.6")
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=0.6"])
        .args(["-t", "0.6", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "ffmpeg could not make the fixture clip");
    std::fs::read(&path).unwrap()
}

async fn install_default_corpus(t: &TestApp, admin: &Auth) -> String {
    let bundle = make_bundle(t.dir.path(), &[]).await;
    let r = t
        .install(admin, &[("file", Some("Editor Corpus.tar.zst"), &bundle)])
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    r.body["name"].as_str().unwrap().to_string()
}

async fn send_raw(t: &TestApp, method: Method, uri: &str, auth: &Auth, body: Option<Value>) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut b = Request::builder().method(method).uri(uri);
    b = with_auth(b, auth);
    let req = match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = t.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, bytes)
}

#[tokio::test]
async fn permissions_gate_read_and_edit() {
    let t = TestApp::new().await;
    let admin = t.setup_admin().await;
    let guest = t.create_user(&admin, "guest_u", &["guest"]).await;
    let editor = t.create_user(&admin, "editor_u", &["editor"]).await;
    let name = install_default_corpus(&t, &admin).await;

    // Unauthenticated gets 401.
    assert_eq!(
        t.get(&format!("/api/corpora/{name}/sources"), &Auth::None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );

    // Guest holds corpus.read: read endpoints succeed.
    assert_eq!(
        t.get(&format!("/api/corpora/{name}/sources"), &guest)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        t.get(&format!("/api/corpora/{name}/clips"), &guest)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        t.get(&format!("/api/corpora/{name}/diagnostics"), &guest)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        t.get(
            &format!("/api/corpora/{name}/splice/lookup?word=hello"),
            &guest
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        t.get(&format!("/api/corpora/{name}/splice/recipes"), &guest)
            .await
            .status,
        StatusCode::OK
    );

    // Guest lacks corpus.edit: all mutation endpoints return 403.
    let add = t
        .post(
            &format!("/api/corpora/{name}/clips"),
            &guest,
            json!({ "source_id": 1, "word": "test", "start_time": 0.1, "end_time": 0.3 }),
        )
        .await;
    assert_eq!(add.status, StatusCode::FORBIDDEN);

    let patch = t
        .call(
            Method::PATCH,
            &format!("/api/corpora/{name}/clips/1"),
            &guest,
            Some(json!({ "word": "test", "start_time": 0.1, "end_time": 0.3 })),
        )
        .await;
    assert_eq!(patch.status, StatusCode::FORBIDDEN);

    let del = t
        .call(
            Method::DELETE,
            &format!("/api/corpora/{name}/clips/1"),
            &guest,
            None,
        )
        .await;
    assert_eq!(del.status, StatusCode::FORBIDDEN);

    let save_r = t
        .post(
            &format!("/api/corpora/{name}/splice/recipes/cat"),
            &guest,
            json!({ "groups": [{ "phones": ["K", "AE", "T"], "from": ["hello"] }] }),
        )
        .await;
    assert_eq!(save_r.status, StatusCode::FORBIDDEN);

    let del_r = t
        .call(
            Method::DELETE,
            &format!("/api/corpora/{name}/splice/recipes/cat"),
            &guest,
            None,
        )
        .await;
    assert_eq!(del_r.status, StatusCode::FORBIDDEN);

    // Editor holds corpus.edit: mutation succeeds.
    let add_ed = t
        .post(
            &format!("/api/corpora/{name}/clips"),
            &editor,
            json!({ "source_id": 1, "word": "cat", "start_time": 0.1, "end_time": 0.3 }),
        )
        .await;
    assert_eq!(add_ed.status, StatusCode::OK, "{:?}", add_ed.body);
    let cid = add_ed.body["id"].as_i64().unwrap();

    let patch_ed = t
        .call(
            Method::PATCH,
            &format!("/api/corpora/{name}/clips/{cid}"),
            &editor,
            Some(json!({ "word": "cats", "start_time": 0.12, "end_time": 0.35 })),
        )
        .await;
    assert_eq!(patch_ed.status, StatusCode::OK, "{:?}", patch_ed.body);
    assert_eq!(patch_ed.body["word"], "cats");

    let save_ed = t
        .post(
            &format!("/api/corpora/{name}/splice/recipes/dog"),
            &editor,
            json!({ "groups": [{ "phones": ["D", "AO", "G"], "from": ["hello"] }] }),
        )
        .await;
    assert_eq!(save_ed.status, StatusCode::OK, "{:?}", save_ed.body);

    let del_r_ed = t
        .call(
            Method::DELETE,
            &format!("/api/corpora/{name}/splice/recipes/dog"),
            &editor,
            None,
        )
        .await;
    assert_eq!(del_r_ed.status, StatusCode::NO_CONTENT);

    let del_ed = t
        .call(
            Method::DELETE,
            &format!("/api/corpora/{name}/clips/{cid}"),
            &editor,
            None,
        )
        .await;
    assert_eq!(del_ed.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn sources_clips_crud_cache_and_pool_invalidation() {
    let t = TestApp::new().await;
    let admin = t.setup_admin().await;
    let name = install_default_corpus(&t, &admin).await;

    let sources = t.get(&format!("/api/corpora/{name}/sources"), &admin).await;
    assert_eq!(sources.status, StatusCode::OK);
    assert_eq!(sources.body.as_array().unwrap().len(), 2);
    assert_eq!(sources.body[0]["id"], 1);
    assert_eq!(sources.body[0]["file"], "downloads/v1.mp4");
    assert_eq!(sources.body[0]["clips"], 2);
    assert_eq!(sources.body[0]["noises"], 0);
    assert_eq!(sources.body[1]["clips"], 1);

    // Filter and paginate clips.
    let all = t.get(&format!("/api/corpora/{name}/clips"), &admin).await;
    assert_eq!(all.status, StatusCode::OK);
    assert_eq!(all.body.as_array().unwrap().len(), 3);

    let page1 = t
        .get(&format!("/api/corpora/{name}/clips?limit=2&offset=0"), &admin)
        .await;
    let page2 = t
        .get(&format!("/api/corpora/{name}/clips?limit=2&offset=2"), &admin)
        .await;
    assert_eq!(page1.body.as_array().unwrap().len(), 2);
    assert_eq!(page2.body.as_array().unwrap().len(), 1);

    let by_src = t
        .get(&format!("/api/corpora/{name}/clips?source_id=2"), &admin)
        .await;
    assert_eq!(by_src.body.as_array().unwrap().len(), 1);
    assert_eq!(by_src.body[0]["word"], "hello");

    let by_q = t
        .get(&format!("/api/corpora/{name}/clips?q=wor"), &admin)
        .await;
    assert_eq!(by_q.body.as_array().unwrap().len(), 1);
    assert_eq!(by_q.body[0]["word"], "world");

    // Warm up the pool and summary cache before editing.
    let lookup_before = t
        .get(
            &format!("/api/corpora/{name}/splice/lookup?word=cat"),
            &admin,
        )
        .await;
    assert_eq!(lookup_before.status, StatusCode::OK);
    assert!(lookup_before.body["candidates"]["AE"]
        .as_array()
        .unwrap()
        .is_empty());

    let summary_before = t.get("/api/corpora", &admin).await;
    assert_eq!(summary_before.body[0]["clips"], 3);
    assert_eq!(summary_before.body[0]["words"], 2);

    // Add a new word clip ("cat" -> K AE T) and a noise clip.
    let added = t
        .post(
            &format!("/api/corpora/{name}/clips"),
            &admin,
            json!({ "source_id": 1, "word": "cat", "start_time": 0.9, "end_time": 1.2 }),
        )
        .await;
    assert_eq!(added.status, StatusCode::OK, "{:?}", added.body);
    let cat_id = added.body["id"].as_i64().unwrap();
    assert_eq!(added.body["kind"], "word");
    assert_eq!(added.body["source_file"], "downloads/v1.mp4");

    let added_noise = t
        .post(
            &format!("/api/corpora/{name}/clips"),
            &admin,
            json!({ "source_id": 1, "kind": "noise", "word": "clap", "start_time": 1.3, "end_time": 1.5 }),
        )
        .await;
    assert_eq!(added_noise.status, StatusCode::OK, "{:?}", added_noise.body);
    let noise_id = added_noise.body["id"].as_i64().unwrap();
    assert_eq!(added_noise.body["kind"], "noise");

    // Summary cache was invalidated immediately.
    let summary_after = t.get("/api/corpora", &admin).await;
    assert_eq!(summary_after.body[0]["clips"], 4);
    assert_eq!(summary_after.body[0]["words"], 3);

    // Pool was dropped, so splice lookup now sees the added "cat" clip.
    let lookup_after = t
        .get(
            &format!("/api/corpora/{name}/splice/lookup?word=cat"),
            &admin,
        )
        .await;
    assert_eq!(lookup_after.status, StatusCode::OK);
    let ae_cands = lookup_after.body["candidates"]["AE"].as_array().unwrap();
    assert_eq!(ae_cands.len(), 1);
    assert_eq!(ae_cands[0]["word"], "cat");
    assert_eq!(ae_cands[0]["clip_id"], cat_id);

    // Kind filtering.
    let noises = t
        .get(&format!("/api/corpora/{name}/clips?kind=noise"), &admin)
        .await;
    assert_eq!(noises.body.as_array().unwrap().len(), 1);
    assert_eq!(noises.body[0]["word"], "clap");

    let all_kinds = t
        .get(&format!("/api/corpora/{name}/clips?kind=all"), &admin)
        .await;
    assert_eq!(all_kinds.body.as_array().unwrap().len(), 5);

    // Update and delete clips, plus validation checks.
    let bad_span = t
        .post(
            &format!("/api/corpora/{name}/clips"),
            &admin,
            json!({ "source_id": 1, "word": "bad", "start_time": 0.5, "end_time": 0.5 }),
        )
        .await;
    assert_eq!(bad_span.status, StatusCode::UNPROCESSABLE_ENTITY);

    let bad_word = t
        .post(
            &format!("/api/corpora/{name}/clips"),
            &admin,
            json!({ "source_id": 1, "word": "   ", "start_time": 0.1, "end_time": 0.2 }),
        )
        .await;
    assert_eq!(bad_word.status, StatusCode::UNPROCESSABLE_ENTITY);

    let updated = t
        .call(
            Method::PATCH,
            &format!("/api/corpora/{name}/clips/{cat_id}"),
            &admin,
            Some(json!({ "word": "bat", "start_time": 0.91, "end_time": 1.19 })),
        )
        .await;
    assert_eq!(updated.status, StatusCode::OK, "{:?}", updated.body);
    assert_eq!(updated.body["word"], "bat");

    let del_word = t
        .call(
            Method::DELETE,
            &format!("/api/corpora/{name}/clips/{cat_id}"),
            &admin,
            None,
        )
        .await;
    assert_eq!(del_word.status, StatusCode::NO_CONTENT);
    assert_eq!(
        t.call(
            Method::DELETE,
            &format!("/api/corpora/{name}/clips/{cat_id}"),
            &admin,
            None,
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );

    let del_noise = t
        .call(
            Method::DELETE,
            &format!("/api/corpora/{name}/clips/{noise_id}?kind=noise"),
            &admin,
            None,
        )
        .await;
    assert_eq!(del_noise.status, StatusCode::NO_CONTENT);

    let summary_final = t.get("/api/corpora", &admin).await;
    assert_eq!(summary_final.body[0]["clips"], 3);
}

#[tokio::test]
async fn media_streams_and_confines_paths() {
    let t = TestApp::new().await;
    let admin = t.setup_admin().await;
    let name = install_default_corpus(&t, &admin).await;

    // Source 1 exists on disk ("fake video").
    let (status, _, bytes) = send_raw(
        &t,
        Method::GET,
        &format!("/api/corpora/{name}/media/1"),
        &admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"fake video");

    // Source 2 is in DB (`downloads/v2.mp4`) but missing on disk -> 404.
    let (status, _, _) = send_raw(
        &t,
        Method::GET,
        &format!("/api/corpora/{name}/media/2"),
        &admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Unknown source -> 404.
    let (status, _, _) = send_raw(
        &t,
        Method::GET,
        &format!("/api/corpora/{name}/media/999"),
        &admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Insert an escaped path directly into corpus.db and verify refusal.
    let secret = t.dir.path().join("outside.mp4");
    std::fs::write(&secret, b"secret outside corpus").unwrap();
    let db_path = t
        .dir
        .path()
        .join("data")
        .join("corpora")
        .join(&name)
        .join("corpus.db");
    let mut conn = SqliteConnectOptions::new()
        .filename(&db_path)
        .journal_mode(SqliteJournalMode::Delete)
        .connect()
        .await
        .unwrap();
    sqlx::query("INSERT INTO sources (id, video_id, source_file) VALUES (3, 'evil', '../../../outside.mp4'), (4, 'abs', '/etc/passwd')")
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();

    for sid in [3, 4] {
        let (status, _, _) = send_raw(
            &t,
            Method::GET,
            &format!("/api/corpora/{name}/media/{sid}"),
            &admin,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "escaped source {sid} must be refused");
    }
}

#[tokio::test]
async fn diagnostics_and_recipe_crud_and_validation() {
    let t = TestApp::new().await;
    let admin = t.setup_admin().await;
    let name = install_default_corpus(&t, &admin).await;

    let diag = t
        .get(&format!("/api/corpora/{name}/diagnostics"), &admin)
        .await;
    assert_eq!(diag.status, StatusCode::OK, "{:?}", diag.body);
    assert_eq!(diag.body["clips"], 3);
    assert_eq!(diag.body["words"], 2);
    assert_eq!(diag.body["noises"], 0);
    assert_eq!(diag.body["sources"], 2);
    assert_eq!(diag.body["edited"], 0);
    assert_eq!(diag.body["recipes"], 0);
    assert_eq!(diag.body["boundary_reports"], 0);
    assert_eq!(diag.body["missing_files"], json!(["downloads/v2.mp4"]));
    assert_eq!(diag.body["invalid_clips"], 0);

    // Recipe list initially empty.
    let recipes = t
        .get(&format!("/api/corpora/{name}/splice/recipes"), &admin)
        .await;
    assert_eq!(recipes.status, StatusCode::OK);
    assert_eq!(recipes.body, json!([]));

    // Invalid recipe groups -> 422.
    for bad in [
        json!({ "groups": "not-an-array" }),
        json!({ "groups": [] }),
        json!({ "groups": [{ "from": ["hello"] }] }),
        json!({ "groups": [{ "phones": [], "from": ["hello"] }] }),
        json!({ "groups": [{ "phones": ["HH"], "from": ["hello"], "clip_id": 1, "start": 0.5, "end": 0.2 }] }),
    ] {
        let r = t
            .post(
                &format!("/api/corpora/{name}/splice/recipes/hello"),
                &admin,
                bad.clone(),
            )
            .await;
        assert_eq!(
            r.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "expected 422 for {bad}: {:?}",
            r.body
        );
    }

    // Valid recipe save -> appears in list, diagnostics, and splice lookup.
    let groups = json!([
        { "phones": ["K", "AE"], "from": ["cat"] },
        { "phones": ["T"], "from": ["world"], "clip_id": 2, "start": 0.7, "end": 0.9 }
    ]);
    let save = t
        .post(
            &format!("/api/corpora/{name}/splice/recipes/Cat"),
            &admin,
            json!({ "groups": groups }),
        )
        .await;
    assert_eq!(save.status, StatusCode::OK, "{:?}", save.body);

    let list = t
        .get(&format!("/api/corpora/{name}/splice/recipes"), &admin)
        .await;
    assert_eq!(list.body.as_array().unwrap().len(), 1);
    assert_eq!(list.body[0]["word"], "cat");
    assert_eq!(list.body[0]["groups"], groups);

    let diag2 = t
        .get(&format!("/api/corpora/{name}/diagnostics"), &admin)
        .await;
    assert_eq!(diag2.body["recipes"], 1);

    let lookup = t
        .get(
            &format!("/api/corpora/{name}/splice/lookup?word=cat"),
            &admin,
        )
        .await;
    assert_eq!(lookup.status, StatusCode::OK, "{:?}", lookup.body);
    assert_eq!(lookup.body["word"], "cat");
    assert_eq!(lookup.body["mode"], "strict");
    assert_eq!(lookup.body["phonemes"], json!(["K", "AE", "T"]));
    assert_eq!(lookup.body["saved_recipe"], groups);
    assert!(lookup.body["candidates"].is_object());

    // Delete recipe.
    let del = t
        .call(
            Method::DELETE,
            &format!("/api/corpora/{name}/splice/recipes/cat"),
            &admin,
            None,
        )
        .await;
    assert_eq!(del.status, StatusCode::NO_CONTENT);
    assert_eq!(
        t.call(
            Method::DELETE,
            &format!("/api/corpora/{name}/splice/recipes/cat"),
            &admin,
            None,
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );

    let lookup2 = t
        .get(
            &format!("/api/corpora/{name}/splice/lookup?word=cat"),
            &admin,
        )
        .await;
    assert!(lookup2.body["saved_recipe"].is_null());

    // Test edited column & invalid_clips & boundary_reports in diagnostics.
    let db_path = t
        .dir
        .path()
        .join("data")
        .join("corpora")
        .join(&name)
        .join("corpus.db");
    let mut conn = SqliteConnectOptions::new()
        .filename(&db_path)
        .journal_mode(SqliteJournalMode::Delete)
        .connect()
        .await
        .unwrap();
    sqlx::query("ALTER TABLE word_clips ADD COLUMN edited INTEGER DEFAULT 0")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("CREATE TABLE boundary_reports (clip_id INTEGER NOT NULL, count INTEGER NOT NULL)")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO boundary_reports (clip_id, count) VALUES (1, 3), (2, 2)")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO word_clips (source_id, word, start_time, end_time, source_file) VALUES (1, '', 0.5, 0.2, 'downloads/v1.mp4')")
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();

    // Editing clip 1 sets edited = 1 when the column exists.
    let edited = t
        .call(
            Method::PATCH,
            &format!("/api/corpora/{name}/clips/1"),
            &admin,
            Some(json!({ "word": "hello", "start_time": 0.05, "end_time": 0.4 })),
        )
        .await;
    assert_eq!(edited.status, StatusCode::OK, "{:?}", edited.body);
    assert_eq!(edited.body["edited"], true);

    let diag3 = t
        .get(&format!("/api/corpora/{name}/diagnostics"), &admin)
        .await;
    assert_eq!(diag3.body["edited"], 1);
    assert_eq!(diag3.body["boundary_reports"], 5);
    assert_eq!(diag3.body["invalid_clips"], 1);
}

#[tokio::test]
async fn splice_lookup_phonemes_and_candidates() {
    let t = TestApp::new().await;
    let admin = t.setup_admin().await;
    let name = install_default_corpus(&t, &admin).await;

    let r = t
        .get(
            &format!("/api/corpora/{name}/splice/lookup?word=low"),
            &admin,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.body["word"], "low");
    assert_eq!(r.body["mode"], "strict");
    assert_eq!(r.body["phonemes"], json!(["L", "OW"]));
    let l_cands = r.body["candidates"]["L"].as_array().unwrap();
    assert!(!l_cands.is_empty());
    assert!(l_cands.iter().any(|c| c["word"] == "hello"));
    assert!(l_cands.iter().any(|c| c["word"] == "world"));
    let ow_cands = r.body["candidates"]["OW"].as_array().unwrap();
    assert!(ow_cands.iter().any(|c| c["word"] == "hello"));

    // Invalid mode -> 422.
    let bad = t
        .get(
            &format!("/api/corpora/{name}/splice/lookup?word=low&mode=invalid"),
            &admin,
        )
        .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);

    // Preview validation even without ffmpeg.
    let empty_prev = t
        .post(
            &format!("/api/corpora/{name}/splice/preview"),
            &admin,
            json!({ "segments": [] }),
        )
        .await;
    assert_eq!(empty_prev.status, StatusCode::UNPROCESSABLE_ENTITY);

    let too_long = t
        .post(
            &format!("/api/corpora/{name}/splice/preview"),
            &admin,
            json!({ "segments": [{ "clip_id": 1, "start": 0.0, "end": 16.0 }] }),
        )
        .await;
    assert_eq!(too_long.status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn waveform_and_splice_preview_with_ffmpeg() {
    if !have_ffmpeg() {
        return;
    }
    let t = TestApp::new().await;
    let admin = t.setup_admin().await;
    let mp4 = make_av_mp4(t.dir.path());

    // Build a bundle with a real av.mp4 for downloads/v1.mp4.
    let db = t.dir.path().join("av-corpus.db");
    make_corpus_db(&db).await;
    let db_bytes = std::fs::read(&db).unwrap();
    let mut b = tar::Builder::new(Vec::new());
    raw_entry(&mut b, "corpus.db", EntryType::Regular, &db_bytes, None);
    raw_entry(&mut b, "downloads/", EntryType::Directory, b"", None);
    raw_entry(&mut b, "downloads/v1.mp4", EntryType::Regular, &mp4, None);
    let bundle = zstd::encode_all(&b.into_inner().unwrap()[..], 3).unwrap();

    let res = t
        .install(&admin, &[("file", Some("av-corpus.tar.zst"), &bundle)])
        .await;
    assert_eq!(res.status, StatusCode::OK, "{:?}", res.body);

    let wf = t
        .get(
            "/api/corpora/av-corpus/waveform?source_id=1&start=0&duration=0.5&buckets=50",
            &admin,
        )
        .await;
    assert_eq!(wf.status, StatusCode::OK, "{:?}", wf.body);
    assert_eq!(wf.body["start"], 0.0);
    assert_eq!(wf.body["duration"], 0.5);
    let peaks = wf.body["peaks"].as_array().unwrap();
    assert!(!peaks.is_empty() && peaks.len() <= 50);
    for p in peaks {
        let lo = p[0].as_f64().unwrap();
        let hi = p[1].as_f64().unwrap();
        assert!(lo <= hi && lo >= -1.5 && hi <= 1.5);
    }

    let (status, headers, wav) = send_raw(
        &t,
        Method::POST,
        "/api/corpora/av-corpus/splice/preview",
        &admin,
        Some(json!({
            "segments": [
                { "clip_id": 1, "start": 0.0, "end": 0.2 },
                { "clip_id": 2, "start": 0.2, "end": 0.4 }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&wav));
    assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), "audio/wav");
    assert!(wav.starts_with(b"RIFF"), "expected RIFF WAV header");
    assert!(wav.len() > 44);
}

#[tokio::test]
async fn clip_spans_past_source_duration_are_rejected_and_counted() {
    let t = TestApp::new().await;
    let admin = t.setup_admin().await;
    let name = install_default_corpus(&t, &admin).await;

    // Give source 1 a recorded duration of 0.6 s. The fixture's 0.5..0.9 clip
    // then already lies past it.
    let db_path = t
        .dir
        .path()
        .join("data")
        .join("corpora")
        .join(&name)
        .join("corpus.db");
    let mut conn = SqliteConnectOptions::new()
        .filename(&db_path)
        .journal_mode(SqliteJournalMode::Delete)
        .connect()
        .await
        .unwrap();
    sqlx::query("ALTER TABLE sources ADD COLUMN duration REAL")
        .execute(&mut conn)
        .await
        .unwrap();
    sqlx::query("UPDATE sources SET duration = 0.6 WHERE id = 1")
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();

    // Adding a clip past the source duration is refused with 422.
    for body in [
        json!({ "source_id": 1, "word": "late", "start_time": 0.7, "end_time": 1.2 }),
        json!({ "source_id": 1, "word": "late", "start_time": 0.65, "end_time": 0.9 }),
    ] {
        let r = t
            .post(&format!("/api/corpora/{name}/clips"), &admin, body.clone())
            .await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "expected 422 for {body}: {:?}", r.body);
    }

    // A span inside the duration is still accepted.
    let inside = t
        .post(
            &format!("/api/corpora/{name}/clips"),
            &admin,
            json!({ "source_id": 1, "word": "early", "start_time": 0.1, "end_time": 0.5 }),
        )
        .await;
    assert_eq!(inside.status, StatusCode::OK, "{:?}", inside.body);

    // Editing a clip past the duration is refused too.
    let past = t
        .call(
            Method::PATCH,
            &format!("/api/corpora/{name}/clips/1"),
            &admin,
            Some(json!({ "word": "hello", "start_time": 0.0, "end_time": 1.0 })),
        )
        .await;
    assert_eq!(past.status, StatusCode::UNPROCESSABLE_ENTITY, "{:?}", past.body);

    // Diagnostics count the one fixture clip (0.5..0.9) past the duration.
    let diag = t
        .get(&format!("/api/corpora/{name}/diagnostics"), &admin)
        .await;
    assert_eq!(diag.status, StatusCode::OK, "{:?}", diag.body);
    assert_eq!(diag.body["out_of_range"], 1);
}