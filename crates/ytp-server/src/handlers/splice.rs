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
    let word2 = word.clone();
    let mode2 = mode.clone();
    let (phonemes, auto_segments, candidates) = tokio::task::spawn_blocking(move || {
        let _scope = pool.scope();
        let raw = word_to_phonemes(&word2)
            .or_else(|| (mode2 != "strict").then(|| guess_phonemes(&word2)).flatten());
        let phonemes: Vec<String> = raw
            .map(|ps| ps.into_iter().map(|p| equiv(&p).to_string()).collect())
            .unwrap_or_default();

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
                    list.push((
                        craw.len(),
                        json!({
                            "clip_id": clip_id,
                            "word": c.word,
                            "source_id": c.source_id,
                            "start_time": c.start_time,
                            "end_time": c.end_time,
                        }),
                    ));
                }
            }
            list.sort_by_key(|(plen, _)| *plen);
            let items: Vec<Value> = list.into_iter().take(200).map(|(_, v)| v).collect();
            candidates.insert(ph.clone(), items);
        }

        (phonemes, auto_segments, candidates)
    })
    .await
    .map_err(Error::internal)?;

    Ok(Json(json!({
        "word": word,
        "mode": mode,
        "phonemes": phonemes,
        "auto_segments": auto_segments,
        "candidates": candidates,
        "saved_recipe": saved_recipe,
    })))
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
}

#[derive(Deserialize)]
pub struct PreviewBody {
    pub segments: Vec<PreviewSegment>,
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

    let wav = tokio::task::spawn_blocking(move || -> ytp_core::Result<Vec<u8>> {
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

    let mut res = (StatusCode::OK, wav).into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(res)
}
