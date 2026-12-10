use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use ytp_core::Error;
use ytp_corpus::edit::validate_word;
use ytp_corpus::RecipeEntry;
use ytp_media::proc::{self, RunError};
use ytp_splice::phoneme_splice::{find_phoneme_splice, SpliceCtx};
use ytp_splice::{AudioCache, PyRandom};
use ytp_text::phonemes::equiv;
use ytp_text::{guess_phonemes, word_to_phonemes};

use crate::auth::{ClientIp, CurrentUser};
use crate::error::{ApiJson, ApiPath, ApiQuery, ApiResult};
use crate::AppState;

#[derive(Deserialize)]
pub struct LookupQuery {
    pub word: String,
    #[serde(default)]
    pub mode: Option<String>,
}

pub async fn lookup(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
    ApiQuery(q): ApiQuery<LookupQuery>,
) -> ApiResult<Json<Value>> {
    let word = validate_word(&q.word)?;
    let mode = q.mode.as_deref().unwrap_or("strict").trim().to_string();
    if !matches!(mode.as_str(), "strict" | "loose" | "desperate") {
        return Err(Error::invalid("mode must be 'strict', 'loose', or 'desperate'").into());
    }

    let pool = st.jobs.pool(&st, &name).await?;
    let recipes = st.corpora.list_recipes(&name).await?;
    let saved_recipe = recipes
        .into_iter()
        .find(|r| r.word.eq_ignore_ascii_case(&word))
        .map(|r| r.groups);

    let st2 = st.clone();
    let name2 = name.clone();
    let word2 = word.clone();
    let mode2 = mode.clone();
    let (phonemes, known, pron, exact, exact_total, auto_segments, candidates) =
        tokio::task::spawn_blocking(move || {
            let _scope = pool.scope();
            let word_lower = word2.to_lowercase();
            let direct = word_to_phonemes(&word_lower);
            let known = direct.is_some();
            let global_csv =
                std::fs::read_to_string(st2.config.data_dir.join(ytp_corpus::data::PRONUNCIATIONS))
                    .ok();
            let voice_csv = std::fs::read_to_string(
                st2.corpora
                    .dir(&name2)
                    .join(ytp_corpus::data::PRONUNCIATIONS),
            )
            .ok();
            let udict =
                ytp_text::userdict::UserDict::from_csv(global_csv.as_deref(), voice_csv.as_deref());
            let dict_key = dict_word(&word2);
            let pron: Option<Value> = udict
                .entry(&dict_key)
                .or_else(|| udict.entry(&word_lower))
                .map(|(origin, val)| {
                let scope = match origin {
                    ytp_text::userdict::Origin::All => "all",
                    ytp_text::userdict::Origin::Voice => "voice",
                };
                json!({ "scope": scope, "value": val })
            });
            let raw = direct
                .or_else(|| (mode2 != "strict").then(|| guess_phonemes(&word_lower)).flatten());
            let phonemes: Vec<String> = raw
                .map(|ps| ps.into_iter().map(|p| equiv(&p).to_string()).collect())
                .unwrap_or_default();

            let exact_clips = pool.word_clips(&word_lower);
            let exact_total = exact_clips.len();
            let exact: Vec<Value> = exact_clips
                .into_iter()
                .take(50)
                .map(|c| {
                    let rating = c.id.map(|id| pool.vote(&word_lower, id)).unwrap_or(0);
                    let mut ratings = serde_json::Map::new();
                    if rating != 0 {
                        ratings.insert(word_lower.clone(), json!(rating));
                    }
                    json!({
                        "id": c.id,
                        "source_id": c.source_id,
                        "start_time": c.start_time,
                        "end_time": c.end_time,
                        "duration": ((c.end_time - c.start_time) * 1000.0).round() / 1000.0,
                        "ratings": ratings,
                    })
                })
                .collect();

            let audio = AudioCache::new(st2.renderer.audio());
            let cx = SpliceCtx {
                pool: &pool,
                tone: None,
                audio: &audio,
            };
            let mut rng = PyRandom::from_str_seed(&word2);
            let penalty = pool.penalties(&word2);
            let auto_segments: Vec<Value> = find_phoneme_splice(
                &cx,
                &mut rng,
                &word2,
                &penalty,
                &mode2,
                pool.max_units(),
            )
            .unwrap_or_default()
            .into_iter()
            .map(|seg| {
                json!({
                    "clip_id": seg.id,
                    "source_id": seg.source_id,
                    "word": seg.spliced_from.as_deref().unwrap_or(&seg.word),
                    "start_time": seg.start_time,
                    "end_time": seg.end_time,
                    "approx": seg.approx,
                    "cut": seg.cut,
                    "phones": seg.unit.as_ref().map(|u| &u.phones),
                    "at": seg.unit.as_ref().map(|u| u.at),
                })
            })
            .collect();

            let mut candidates: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            for ph in &phonemes {
                if candidates.contains_key(ph) {
                    continue;
                }
                let mut list = Vec::new();
                for (cword, clip_idxs) in &pool.by_word {
                    let Some(craw) = word_to_phonemes(&cword.to_lowercase()) else {
                        continue;
                    };
                    if !craw.iter().any(|p| equiv(p) == ph) {
                        continue;
                    }
                    for &ci in clip_idxs {
                        let c = &pool.clips[ci];
                        let Some(clip_id) = c.id else { continue };
                        let rating = pool.vote(&word_lower, clip_id);
                        let mut ratings = serde_json::Map::new();
                        if rating != 0 {
                            ratings.insert(word_lower.clone(), json!(rating));
                        }
                        list.push((
                            craw.len(),
                            json!({
                                "clip_id": clip_id,
                                "word": c.word,
                                "source_id": c.source_id,
                                "start_time": c.start_time,
                                "end_time": c.end_time,
                                "ratings": ratings,
                            }),
                        ));
                    }
                }
                list.sort_by_key(|(plen, _)| *plen);
                let items: Vec<Value> = list.into_iter().take(200).map(|(_, v)| v).collect();
                candidates.insert(ph.clone(), items);
            }

            (
                phonemes,
                known,
                pron,
                exact,
                exact_total,
                auto_segments,
                candidates,
            )
        })
        .await
        .map_err(Error::internal)?;

    Ok(Json(json!({
        "word": word,
        "mode": mode,
        "known": known,
        "pron": pron,
        "exact": exact,
        "exact_total": exact_total,
        "phonemes": phonemes,
        "auto_segments": auto_segments,
        "candidates": candidates,
        "saved_recipe": saved_recipe,
    })))
}

#[derive(Deserialize)]
pub struct SourcesQuery {
    pub phones: String,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET /api/corpora/{name}/splice/sources?phones=...&limit=30`
pub async fn sources(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
    ApiQuery(q): ApiQuery<SourcesQuery>,
) -> ApiResult<Json<Value>> {
    let raw_phones: Vec<String> = q
        .phones
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(|s| s.trim().trim_end_matches(|c: char| c.is_ascii_digit()).to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    if raw_phones.is_empty() {
        return Err(Error::invalid("phones is required").into());
    }
    let limit = q.limit.unwrap_or(30).clamp(1, 200);
    let pool = st.jobs.pool(&st, &name).await?;
    let phones_clone = raw_phones.clone();
    let items = tokio::task::spawn_blocking(move || {
        let _scope = pool.scope();
        let refs: Vec<&str> = phones_clone.iter().map(String::as_str).collect();
        let found = pool.find_splice_sources(&refs, limit);
        found
            .into_iter()
            .map(|src| {
                let clip_list: Vec<Value> = src
                    .clip_indices
                    .iter()
                    .take(25)
                    .map(|&ci| {
                        let c = pool.clip(ci);
                        json!({
                            "id": c.id,
                            "source_id": c.source_id,
                            "start_time": c.start_time,
                            "end_time": c.end_time,
                            "duration": ((c.end_time - c.start_time) * 1000.0).round() / 1000.0,
                        })
                    })
                    .collect();
                json!({
                    "word": src.word,
                    "pos": src.pos,
                    "phones": &*src.phones,
                    "clips": src.clips,
                    "cuts": src.cuts,
                    "after_vowel": src.after_vowel,
                    "function_word": src.function_word,
                    "longest": src.longest,
                    "clip_list": clip_list,
                    "clip_indices": src.clip_indices,
                })
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(Error::internal)?;

    Ok(Json(json!({
        "phones": raw_phones,
        "sources": items,
    })))
}

#[derive(Deserialize)]
pub struct SplicePieceBody {
    pub phones: Vec<String>,
    pub source: String,
    #[serde(default)]
    pub clip_id: Option<i64>,
    #[serde(default)]
    pub start: Option<f64>,
    #[serde(default)]
    pub end: Option<f64>,
    #[serde(default)]
    pub render: Option<bool>,
}

/// `POST /api/corpora/{name}/splice/piece`
pub async fn piece(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
    ApiJson(body): ApiJson<SplicePieceBody>,
) -> ApiResult<Json<Value>> {
    if body.phones.is_empty() {
        return Err(Error::invalid("phones must not be empty").into());
    }
    let source_word = validate_word(&body.source)?;
    let source_lower = source_word.to_lowercase();
    let pool = st.jobs.pool(&st, &name).await?;
    let want_render = body.render.unwrap_or(false);
    let ffmpeg = st
        .config
        .ffmpeg
        .clone()
        .unwrap_or_else(|| PathBuf::from("ffmpeg"));

    type ClipPreviewSpec = (Value, Option<(PathBuf, f64, f64)>);
    let (resp, wav_spec) = tokio::task::spawn_blocking(move || -> ytp_core::Result<ClipPreviewSpec> {
        let _scope = pool.scope();
        let mut clips = pool.word_clips(&source_word);
        if clips.is_empty() && source_lower != source_word {
            clips = pool.word_clips(&source_lower);
        }
        let clip = if let Some(cid) = body.clip_id {
            clips
                .iter()
                .copied()
                .find(|c| c.id == Some(cid))
                .or_else(|| pool.clips.iter().find(|c| c.id == Some(cid)))
        } else {
            clips.first().copied()
        }
        .ok_or_else(|| Error::not_found(format!("no clip found for source {:?}", source_word)))?;

        let clip_id = clip.id.unwrap_or(0);
        let src_start = clip.start_time;
        let src_end = clip.end_time;
        let clip_dur = (src_end - src_start).max(0.01);

        let target: Vec<String> = body
            .phones
            .iter()
            .map(|p| equiv(p.trim().trim_end_matches(|c: char| c.is_ascii_digit()).to_ascii_uppercase().as_str()).to_string())
            .collect();

        let (start, end, fell_back) = if let (Some(s), Some(e)) = (body.start, body.end) {
            if !s.is_finite() || !e.is_finite() || s < 0.0 || s >= e {
                return Err(Error::invalid("start and end must be finite with 0 <= start < end"));
            }
            (s, e, false)
        } else if let Some(aligned) = &clip.phones {
            let norm: Vec<String> = aligned
                .iter()
                .map(|(p, _, _)| equiv(p.trim_end_matches(|c: char| c.is_ascii_digit())).to_string())
                .collect();
            if let Some(pos) = norm.windows(target.len()).position(|w| w == target.as_slice()) {
                let s = (src_start + aligned[pos].1).clamp(src_start, src_end);
                let e = (src_start + aligned[pos + target.len() - 1].2).clamp(s + 0.01, src_end);
                (s, e, false)
            } else {
                (src_start, src_end, true)
            }
        } else if let Some(wphones) = word_to_phonemes(&source_lower) {
            let norm: Vec<String> = wphones.iter().map(|p| equiv(p).to_string()).collect();
            if let Some(pos) = norm.windows(target.len()).position(|w| w == target.as_slice()) {
                let n = norm.len().max(1) as f64;
                let s = src_start + clip_dur * (pos as f64 / n);
                let e = (src_start + clip_dur * ((pos + target.len()) as f64 / n)).max(s + 0.01);
                (s, e.min(src_end), true)
            } else {
                (src_start, src_end, true)
            }
        } else {
            (src_start, src_end, true)
        };

        let dur = (end - start).max(0.0);
        let resp = json!({
            "from": source_word,
            "source_id": clip.source_id,
            "clip_id": clip_id,
            "start": (start * 10000.0).round() / 10000.0,
            "end": (end * 10000.0).round() / 10000.0,
            "src_start": (src_start * 10000.0).round() / 10000.0,
            "src_end": (src_end * 10000.0).round() / 10000.0,
            "fell_back": fell_back,
            "duration": (dur * 1000.0).round() / 1000.0,
        });
        let spec = want_render.then(|| (PathBuf::from(&clip.source_file), start, dur));
        Ok((resp, spec))
    })
    .await
    .map_err(Error::internal)??;

    let mut resp = resp;
    if let Some((src_path, start, dur)) = wav_spec {
        if src_path.is_file() && dur > 0.0 && dur <= 15.0 {
            let wav = tokio::task::spawn_blocking(move || -> ytp_core::Result<Vec<u8>> {
                let mut cmd = std::process::Command::new(&ffmpeg);
                cmd.args([
                    "-v",
                    "error",
                    "-nostdin",
                    "-ss",
                    &format!("{start:.4}"),
                    "-t",
                    &format!("{dur:.4}"),
                    "-i",
                ])
                .arg(&src_path)
                .args(["-vn", "-ar", "44100", "-ac", "2", "-f", "wav", "-"]);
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
                Ok(out.stdout)
            })
            .await
            .map_err(Error::internal)??;
            use base64::Engine;
            let b64 = base64::engine::general_purpose::STANDARD.encode(&wav);
            resp["url"] = json!(format!("data:audio/wav;base64,{b64}"));
        }
    }

    Ok(Json(resp))
}

pub async fn list_recipes(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
) -> ApiResult<Json<Vec<RecipeEntry>>> {
    Ok(Json(st.corpora.list_recipes(&name).await?))
}

#[derive(Deserialize)]
pub struct SaveRecipeBody {
    pub groups: Value,
}

pub async fn save_recipe(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath((name, word)): ApiPath<(String, String)>,
    ApiJson(body): ApiJson<SaveRecipeBody>,
) -> ApiResult<Json<Value>> {
    let key = validate_word(&word)?.to_lowercase();
    let groups_json = serde_json::to_string(&body.groups).map_err(Error::internal)?;
    let Some(parsed) = ytp_splice::recipe::parse(&groups_json) else {
        return Err(Error::invalid("invalid recipe groups").into());
    };
    if parsed.is_empty() || parsed.iter().any(|g| g.phones.is_empty()) {
        return Err(Error::invalid("recipe must contain at least one group with phonemes").into());
    }
    for g in &parsed {
        if let Some(cut) = g.cut {
            if !cut.start.is_finite()
                || !cut.end.is_finite()
                || cut.start < 0.0
                || cut.start >= cut.end
            {
                return Err(Error::invalid("recipe cut must have 0 <= start < end").into());
            }
        }
    }

    st.corpora.save_recipe(&name, &key, &groups_json).await?;
    st.jobs.drop_pool(&name);
    st.auth
        .audit(
            Some(&me.user.username),
            "corpus.save_recipe",
            Some(&name),
            Some(json!({ "word": key, "groups": parsed.len() })),
            Some(&ip),
        )
        .await;
    Ok(Json(json!({ "word": key, "groups": body.groups })))
}

pub async fn delete_recipe(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath((name, word)): ApiPath<(String, String)>,
) -> ApiResult<StatusCode> {
    st.corpora.delete_recipe(&name, &word).await?;
    st.jobs.drop_pool(&name);
    st.auth
        .audit(
            Some(&me.user.username),
            "corpus.delete_recipe",
            Some(&name),
            Some(json!({ "word": word.trim().to_lowercase() })),
            Some(&ip),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct PreviewSegment {
    pub clip_id: i64,
    pub start: f64,
    pub end: f64,
    #[serde(default)]
    pub fell_back: Option<bool>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub phones: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub struct PreviewBody {
    pub segments: Vec<PreviewSegment>,
    #[serde(default)]
    pub format: Option<String>,
}

pub async fn preview(
    State(st): State<AppState>,
    _u: CurrentUser,
    ApiPath(name): ApiPath<String>,
    ApiJson(body): ApiJson<PreviewBody>,
) -> ApiResult<Response> {
    if body.segments.is_empty() || body.segments.len() > 32 {
        return Err(Error::invalid("segments must contain between 1 and 32 entries").into());
    }
    let want_mp4 = body
        .format
        .as_deref()
        .is_some_and(|f| f.trim().eq_ignore_ascii_case("mp4"));
    let mut total_dur = 0.0;
    for seg in &body.segments {
        if !seg.start.is_finite() || !seg.end.is_finite() || seg.start < 0.0 || seg.start >= seg.end {
            return Err(Error::invalid("each segment must have finite 0 <= start < end").into());
        }
        total_dur += seg.end - seg.start;
    }
    if total_dur > 15.0 {
        return Err(Error::invalid("total preview duration must be at most 15.0 s").into());
    }

    let fell_back = body.segments.iter().any(|s| s.fell_back.unwrap_or(false));
    let units_json: Vec<Value> = body
        .segments
        .iter()
        .map(|s| {
            json!({
                "from": s.from.as_deref().unwrap_or(""),
                "clip_id": s.clip_id,
                "phones": s.phones.as_deref().unwrap_or(&[]),
                "fell_back": s.fell_back.unwrap_or(false),
                "duration": ((s.end - s.start) * 1000.0).round() / 1000.0,
                "start": s.start,
                "end": s.end,
            })
        })
        .collect();

    let ids: Vec<i64> = body.segments.iter().map(|s| s.clip_id).collect();
    let files = st.corpora.clip_source_files(&name, &ids).await?;
    let inputs: Vec<(PathBuf, f64, f64)> = body
        .segments
        .iter()
        .map(|s| (files[&s.clip_id].clone(), s.start, s.end - s.start))
        .collect();
    let ffmpeg = st
        .config
        .ffmpeg
        .clone()
        .unwrap_or_else(|| PathBuf::from("ffmpeg"));
    let tmp_dir = st.config.data_dir.join("tmp");

    let bytes = tokio::task::spawn_blocking(move || -> ytp_core::Result<Vec<u8>> {
        if want_mp4 {
            let _ = std::fs::create_dir_all(&tmp_dir);
            let out_mp4 = tmp_dir.join(format!(
                "splice-preview-{}-{:016x}.mp4",
                std::process::id(),
                rand::random::<u64>()
            ));
            let mut cmd = std::process::Command::new(&ffmpeg);
            cmd.args(["-y", "-v", "error", "-nostdin"]);
            for (path, start, dur) in &inputs {
                cmd.args(["-ss", &format!("{start:.4}"), "-t", &format!("{dur:.4}"), "-i"])
                    .arg(path);
            }
            let mut graph = String::new();
            let mut concat_in = String::new();
            for i in 0..inputs.len() {
                graph.push_str(&format!(
                    "[{i}:v]scale=480:270:force_original_aspect_ratio=decrease,pad=480:270:(ow-iw)/2:(oh-ih)/2,setsar=1,fps=25[v{i}];\
                     [{i}:a]aresample=44100,aformat=channel_layouts=stereo[a{i}];"
                ));
                concat_in.push_str(&format!("[v{i}][a{i}]"));
            }
            graph.push_str(&format!(
                "{concat_in}concat=n={}:v=1:a=1[vout][aout]",
                inputs.len()
            ));
            cmd.args([
                "-filter_complex",
                &graph,
                "-map",
                "[vout]",
                "-map",
                "[aout]",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
                "-movflags",
                "+faststart",
            ])
            .arg(&out_mp4);
            let out = proc::run(&mut cmd, Duration::from_secs(30), &|| true).map_err(|e| match e {
                RunError::Spawn(err) => Error::internal(format!("ffmpeg unavailable: {err}")),
                RunError::Timeout => Error::internal("ffmpeg timed out"),
                RunError::Cancelled => Error::internal("cancelled"),
            })?;
            if !out.success {
                let _ = std::fs::remove_file(&out_mp4);
                return Err(Error::invalid(format!(
                    "ffmpeg failed: {}",
                    proc::trim_stderr(&out.stderr, 500)
                )));
            }
            let data = std::fs::read(&out_mp4).map_err(Error::from);
            let _ = std::fs::remove_file(&out_mp4);
            return data;
        }

        let mut cmd = std::process::Command::new(&ffmpeg);
        cmd.args(["-v", "error", "-nostdin"]);
        for (path, start, dur) in &inputs {
            cmd.args(["-ss", &format!("{start:.4}"), "-t", &format!("{dur:.4}"), "-i"])
                .arg(path);
        }
        if inputs.len() == 1 {
            cmd.args(["-vn", "-ar", "44100", "-ac", "2", "-f", "wav", "-"]);
        } else {
            let mut graph = String::new();
            let mut concat_in = String::new();
            for i in 0..inputs.len() {
                graph.push_str(&format!(
                    "[{i}:a]aresample=44100,aformat=channel_layouts=stereo[a{i}];"
                ));
                concat_in.push_str(&format!("[a{i}]"));
            }
            graph.push_str(&format!(
                "{concat_in}concat=n={}:v=0:a=1[aout]",
                inputs.len()
            ));
            cmd.args([
                "-filter_complex",
                &graph,
                "-map",
                "[aout]",
                "-f",
                "wav",
                "-",
            ]);
        }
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
        Ok(out.stdout)
    })
    .await
    .map_err(Error::internal)??;

    let mut res = (StatusCode::OK, bytes).into_response();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(if want_mp4 { "video/mp4" } else { "audio/wav" }),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        "x-splice-fell-back",
        HeaderValue::from_static(if fell_back { "1" } else { "0" }),
    );
    if let Ok(v) = HeaderValue::from_str(&crate::ytpmv::ascii_json(&Value::Array(units_json))) {
        h.insert("x-splice-units", v);
    }
    Ok(res)
}

fn dict_word(cell: &str) -> String {
    let trimmed = cell.trim();
    if trimmed.is_ascii() {
        trimmed
            .bytes()
            .filter(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'\'')
            .map(|b| b.to_ascii_lowercase() as char)
            .collect()
    } else {
        trimmed
            .to_lowercase()
            .chars()
            .filter(|&c| ytp_text::is_word_char(c) || c == '\'')
            .collect()
    }
}
