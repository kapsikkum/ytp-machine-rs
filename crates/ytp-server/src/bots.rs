//! The chat bots on the server: [`ServerBackend`] is what `ytp-bot` runs jobs
//! through (the real job manager, MIDI library and encoder, as the bot's
//! service account), [`start`] runs the enabled bots as supervised tasks, and
//! [`status`] reports them on `GET /api/admin/bots`.
//!
//! A bot can never take the server down: each runs in its own task that is
//! restarted with a growing pause if it ends or panics, and a missing service
//! account only leaves that bot waiting.
#![cfg_attr(
    not(any(feature = "matrix", feature = "discord")),
    allow(dead_code, unused_imports)
)]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::State;
use axum::Json;
use rand::distributions::Alphanumeric;
use rand::Rng;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use tokio::task::AbortHandle;
use ytp_auth::{Credential, Permission, Principal, Quota};
use ytp_bot::{
    AppIdentity, BotBackend, BotCore, BotError, BotResult, CoreConfig, DiscordSettings,
    EncodedFile, FinishedJob, JobProgress, MatrixSettings, MidiFile, PartChoice, QueueStatus,
    Settings, SongInfo, SongPart, StatusHandle, Voice,
};
use ytp_core::{Error, JobState};

use crate::auth::{ClientIp, CurrentUser};
use crate::error::{ApiError, ApiJson, ApiPath, ApiResult};
use crate::handlers::ytpmv::{describe_for, queue_render};
use crate::jobs::{check_options, check_text, NewJob};
use crate::AppState;

const POLL: Duration = Duration::from_millis(1000);
const JOB_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const BACKOFF_MAX_SECS: u64 = 60;
const IDENTITY_RETRY: Duration = Duration::from_secs(30);

fn user_error(e: Error) -> BotError {
    match e {
        Error::Internal(_) => BotError::internal(e.to_string()),
        other => BotError::user(other.to_string()),
    }
}

fn api_error(e: ApiError) -> BotError {
    if e.status.is_server_error() {
        BotError::internal(e.message)
    } else {
        BotError::user(e.message)
    }
}

/// What `ytp-bot` runs on: the server's own subsystems.
pub struct ServerBackend {
    st: AppState,
    /// The voice the bots speak in; the first installed corpus until someone
    /// switches it.
    voice: Mutex<Option<String>>,
    tmp: PathBuf,
}

impl ServerBackend {
    pub fn new(st: AppState) -> Self {
        let tmp = st.config.data_dir.join("bot-tmp");
        // A crash can leave encoded uploads behind; nothing here is kept.
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::create_dir_all(&tmp);
        Self {
            st,
            voice: Mutex::new(None),
            tmp,
        }
    }

    async fn load_principal(&self, username: &str) -> BotResult<Principal> {
        let user = self
            .st
            .auth
            .find_user(username)
            .await
            .map_err(user_error)?
            .ok_or_else(|| {
                BotError::internal(format!(
                    "the bot account {username:?} does not exist (create it with `user create {username}`)"
                ))
            })?;
        if user.disabled {
            return Err(BotError::internal(format!(
                "the bot account {username:?} is disabled"
            )));
        }
        let (permissions, quota) = self
            .st
            .auth
            .grants(&user.roles)
            .await
            .map_err(user_error)?;
        Ok(Principal {
            user,
            permissions,
            quota,
            credential: Credential::Token { id: 0 },
        })
    }

    async fn principal(&self, service: &AppIdentity) -> BotResult<Principal> {
        self.load_principal(&service.username).await
    }

    /// The voice to use: the one named, else the bots' current one, else the
    /// first installed.
    async fn resolve_voice(&self, requested: Option<&str>) -> BotResult<String> {
        let wanted = requested
            .map(str::to_string)
            .or_else(|| self.voice.lock().unwrap().clone());
        if let Some(v) = wanted {
            if self.st.corpora.get(&v).await.is_ok() {
                return Ok(v);
            }
            if requested.is_some() {
                return Err(BotError::user(format!(
                    "No voice called {v:?} is installed."
                )));
            }
        }
        self.st
            .corpora
            .list()
            .await
            .map_err(user_error)?
            .into_iter()
            .next()
            .map(|c| c.name)
            .ok_or_else(|| BotError::user("No corpus is installed yet."))
    }

    /// Keep a chat MIDI file in the service account's library; when it is
    /// full, make room by dropping the oldest ones nothing is rendering.
    async fn save_midi(&self, owner: &Principal, midi: &MidiFile) -> BotResult<String> {
        let id = owner.user.id;
        let save = |st: AppState, bytes: Vec<u8>, name: String| async move {
            tokio::task::spawn_blocking(move || st.ytpmv.save(id, &bytes, &name))
                .await
                .map_err(|e| Error::internal(e.to_string()))?
        };
        match save(self.st.clone(), midi.bytes.clone(), midi.name.clone()).await {
            Err(Error::Conflict(_)) => {
                let st = self.st.clone();
                tokio::task::spawn_blocking(move || {
                    let mut library = st.ytpmv.library(id);
                    // Newest first: the tail is the oldest.
                    let old = library.split_off(library.len().saturating_sub(20));
                    for v in old {
                        if let Some(mid) = v["midi_id"].as_str() {
                            if !st.jobs.midi_in_use(id, mid) {
                                let _ = st.ytpmv.delete(id, mid);
                            }
                        }
                    }
                })
                .await
                .map_err(|e| BotError::internal(e.to_string()))?;
                save(self.st.clone(), midi.bytes.clone(), midi.name.clone())
                    .await
                    .map_err(user_error)
            }
            other => other.map_err(user_error),
        }
    }
}

fn part_of(v: &Value) -> SongPart {
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    SongPart {
        id: s("id"),
        name: s("name"),
        role: s("role"),
        instrument: s("instrument"),
        text: v["settings"]["text"]
            .as_str()
            .filter(|t| !t.is_empty())
            .map(str::to_string),
        octave: v["settings"]["octave"].as_i64().unwrap_or(0),
    }
}

fn state_name(s: JobState) -> &'static str {
    match s {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Done => "done",
        JobState::Failed => "failed",
        JobState::Cancelled => "cancelled",
    }
}

fn mime_of(ext: &str) -> &'static str {
    match ext {
        "gif" => "image/gif",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "mkv" => "video/x-matroska",
        _ => "video/mp4",
    }
}

#[async_trait]
impl BotBackend for ServerBackend {
    async fn service_identity(&self, username: &str) -> BotResult<AppIdentity> {
        let p = self.load_principal(username).await?;
        Ok(AppIdentity {
            username: p.user.username.clone(),
            roles: p.user.roles.clone(),
            permissions: p.permissions,
            quota: p.quota,
        })
    }

    async fn grants(&self, roles: &[String]) -> BotResult<(BTreeSet<Permission>, Quota)> {
        self.st.auth.grants(roles).await.map_err(user_error)
    }

    async fn start_ytp(
        &self,
        service: &AppIdentity,
        text: &str,
        subtitles: bool,
        voice: Option<&str>,
    ) -> BotResult<String> {
        let me = self.principal(service).await?;
        let text = check_text(text).map_err(user_error)?;
        let options = json!({});
        check_options(&options).map_err(user_error)?;
        let voice = self.resolve_voice(voice).await?;
        let rec = self
            .st
            .jobs
            .submit(
                &me,
                NewJob {
                    text,
                    voice,
                    captions: subtitles,
                    options,
                },
            )
            .map_err(user_error)?;
        Ok(rec.id)
    }

    async fn ytpmv_info(
        &self,
        service: &AppIdentity,
        midi: &MidiFile,
        voice: Option<&str>,
    ) -> BotResult<SongInfo> {
        let me = self.principal(service).await?;
        let id = self.save_midi(&me, midi).await?;
        let voice = self.resolve_voice(voice).await.ok();
        let v = describe_for(&self.st, me.user.id, &id, voice.as_deref())
            .await
            .map_err(api_error)?;
        Ok(SongInfo {
            midi_id: id,
            title: v["title"].as_str().unwrap_or_default().to_string(),
            description: v["description"].as_str().unwrap_or_default().to_string(),
            parts: v["parts"]
                .as_array()
                .map(|a| a.iter().map(part_of).collect())
                .unwrap_or_default(),
        })
    }

    async fn start_ytpmv(
        &self,
        service: &AppIdentity,
        midi: &MidiFile,
        parts: &[PartChoice],
        options: &Value,
        voice: Option<&str>,
    ) -> BotResult<String> {
        let me = self.principal(service).await?;
        let id = self.save_midi(&me, midi).await?;
        let voice = self.resolve_voice(voice).await.ok();
        let parts: Vec<Value> = parts
            .iter()
            .map(|p| {
                let mut v = p.settings.clone();
                if let Value::Object(m) = &mut v {
                    m.insert("id".into(), json!(p.id));
                }
                v
            })
            .collect();
        let body = json!({
            "midi_id": id,
            "parts": parts,
            "options": options,
            "voice": voice,
        });
        let queued = queue_render(&self.st, &me, &body)
            .await
            .map_err(api_error)?;
        queued["job_id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| BotError::internal("the render was queued without a job id"))
    }

    async fn list_voices(&self) -> BotResult<Vec<Voice>> {
        let corpora = self.st.corpora.list().await.map_err(user_error)?;
        let current = self.voice.lock().unwrap().clone();
        let active = current
            .filter(|c| corpora.iter().any(|x| &x.name == c))
            .or_else(|| corpora.first().map(|c| c.name.clone()));
        Ok(corpora
            .into_iter()
            .map(|c| Voice {
                active: active.as_deref() == Some(c.name.as_str()),
                words: u64::try_from(c.words).ok(),
                name: c.name,
            })
            .collect())
    }

    async fn switch_voice(&self, service: &AppIdentity, name: &str) -> BotResult<Voice> {
        let name = name.trim();
        let corpus = self
            .st
            .corpora
            .get(name)
            .await
            .map_err(|_| BotError::user(format!("No voice called {name:?} is installed.")))?;
        *self.voice.lock().unwrap() = Some(corpus.name.clone());
        tracing::info!(voice = %corpus.name, by = %service.username, "the bots' voice was switched");
        Ok(Voice {
            active: true,
            words: u64::try_from(corpus.words).ok(),
            name: corpus.name,
        })
    }

    async fn queue_status(&self) -> BotResult<QueueStatus> {
        let (running, queued) = self.st.jobs.counts();
        Ok(QueueStatus { running, queued })
    }

    async fn wait_job(
        &self,
        job_id: &str,
        on_progress: &(dyn for<'a> Fn(&'a JobProgress) + Send + Sync),
    ) -> BotResult<FinishedJob> {
        let started = std::time::Instant::now();
        let mut last: Option<(JobState, i32, Option<String>)> = None;
        loop {
            let Some(rec) = self.st.jobs.get(job_id) else {
                return Err(BotError::user("That job has gone."));
            };
            let key = (
                rec.state,
                (rec.progress * 100.0) as i32,
                rec.message.clone(),
            );
            if last.as_ref() != Some(&key) {
                on_progress(&JobProgress {
                    state: state_name(rec.state).into(),
                    progress: rec.progress,
                    message: rec.message.clone(),
                });
                last = Some(key);
            }
            match rec.state {
                JobState::Done => {
                    return Ok(FinishedJob {
                        job_id: rec.id,
                        report: rec.report.unwrap_or(Value::Null),
                        duration: rec.duration,
                    })
                }
                JobState::Failed => {
                    return Err(BotError::user(
                        rec.error.unwrap_or_else(|| "It went wrong.".into()),
                    ))
                }
                JobState::Cancelled => return Err(BotError::user("That job was cancelled.")),
                JobState::Queued | JobState::Running => {}
            }
            if started.elapsed() > JOB_TIMEOUT {
                return Err(BotError::user("That took far too long, so I gave up waiting."));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    async fn encode_result(
        &self,
        service: &AppIdentity,
        job_id: &str,
        preset: &str,
    ) -> BotResult<EncodedFile> {
        let me = self.principal(service).await?;
        let rec = self
            .st
            .jobs
            .get(job_id)
            .ok_or_else(|| BotError::user("That job has gone."))?;
        if rec.state != JobState::Done {
            return Err(BotError::user("That job has no finished video."));
        }
        let input = crate::encode::source_file(&self.st, &rec)
            .ok_or_else(|| BotError::internal("the render has no video file to encode"))?;
        let preset = self
            .st
            .encoder
            .presets()
            .get(preset)
            .cloned()
            .ok_or_else(|| BotError::internal(format!("no encode preset named {preset:?}")))?;
        let ext = preset.extension().to_string();
        let filename = format!("ytp-{job_id}.{ext}");
        let out = self.tmp.join(format!("{job_id}-{}.{ext}", preset.name));

        let st = self.st.clone();
        let overrides = ytp_encode::Overrides {
            max_width: 0,
            max_height: me.quota.max_height,
        };
        let (input2, out2) = (input, out.clone());
        let encoded = tokio::task::spawn_blocking(move || {
            st.encoder
                .encode(&input2, &preset, overrides, &out2, &|_| {}, &|| false)
        })
        .await
        .map_err(|e| BotError::internal(format!("the encoder crashed: {e}")))?;
        match encoded {
            Ok(o) => Ok(EncodedFile {
                path: out,
                filename,
                mime: mime_of(&ext).into(),
                bytes: o.bytes,
            }),
            Err(e) => {
                let _ = std::fs::remove_file(&out);
                Err(BotError::internal(format!("the encode failed: {e}")))
            }
        }
    }

    async fn release(&self, file: &EncodedFile) {
        let _ = tokio::fs::remove_file(&file.path).await;
    }
}

// ── persistent config (<data_dir>/bots.json) ────────────────────────────────

const BOTS_CONFIG_FILE: &str = "bots.json";

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MatrixConfigOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homeserver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rooms: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub users: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admins: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_secs: Option<u64>,
}

impl MatrixConfigOverride {
    fn has_fields(&self) -> bool {
        self.homeserver.is_some()
            || self.user.is_some()
            || self.password.is_some()
            || self.token.is_some()
            || self.device_name.is_some()
            || self.prefix.is_some()
            || self.rooms.is_some()
            || self.users.is_some()
            || self.admins.is_some()
            || self.cooldown_secs.is_some()
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscordConfigOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_commands: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_content: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_install: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guilds: Option<Vec<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<Vec<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub users: Option<Vec<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<String>>,
}

impl DiscordConfigOverride {
    fn has_fields(&self) -> bool {
        self.token.is_some()
            || self.prefix.is_some()
            || self.prefix_commands.is_some()
            || self.message_content.is_some()
            || self.user_install.is_some()
            || self.guilds.is_some()
            || self.channels.is_some()
            || self.users.is_some()
            || self.roles.is_some()
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct BotsConfigFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mv_max_seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matrix: Option<MatrixConfigOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discord: Option<DiscordConfigOverride>,
}

fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join(BOTS_CONFIG_FILE)
}

pub fn load_config_file(data_dir: &Path) -> BotsConfigFile {
    let path = config_path(data_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return BotsConfigFile::default(),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "failed to read bots config");
            return BotsConfigFile::default();
        }
    };
    match serde_json::from_str(&raw) {
        Ok(cfg) => cfg,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "failed to parse bots config");
            BotsConfigFile::default()
        }
    }
}

pub fn save_config_file(data_dir: &Path, cfg: &BotsConfigFile) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let path = config_path(data_dir);
    let tmp = data_dir.join(format!(
        "{BOTS_CONFIG_FILE}.{}.{:x}.tmp",
        std::process::id(),
        rand::random::<u32>()
    ));
    let json = serde_json::to_vec_pretty(cfg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

    let write_res = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        let mut f = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&tmp)?
        };
        #[cfg(not(unix))]
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)?;

        f.write_all(&json)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        drop(f);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, &path)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_res
}

fn normalize_matrix_users(items: Vec<String>) -> HashSet<String> {
    items
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|u| {
            if u.starts_with('@') || u.starts_with('*') {
                u
            } else {
                format!("@{u}")
            }
        })
        .collect()
}

fn parse_role_mappings(items: &[String]) -> HashMap<String, String> {
    items
        .iter()
        .filter_map(|pair| pair.split_once('='))
        .map(|(id, role)| (id.trim().to_string(), role.trim().to_string()))
        .filter(|(id, role)| !id.is_empty() && !role.is_empty())
        .collect()
}

struct ResolvedSettings {
    settings: Settings,
    matrix_view: MatrixSettings,
    discord_view: DiscordSettings,
}

fn resolve_settings(data_dir: &Path) -> ResolvedSettings {
    let mut settings = Settings::from_env();
    let env_prefix = settings.prefix.clone();
    let cfg = load_config_file(data_dir);

    if let Some(v) = cfg
        .service_user
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        settings.service_user = v.to_string();
    }
    if let Some(v) = cfg.default_role.as_deref().map(str::trim) {
        settings.default_role = if v.is_empty() {
            None
        } else {
            Some(v.to_string())
        };
    }
    if let Some(v) = cfg.prefix.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        settings.prefix = v.to_string();
    }
    if let Some(v) = cfg.mv_max_seconds {
        if v.is_finite() && v > 0.0 {
            settings.mv_max_seconds = (v.round() as u64).max(1);
        }
    }
    if let Some(v) = cfg.public_url.as_deref() {
        settings.public_url = v.trim().trim_end_matches('/').to_string();
    }

    let session_file = Some(data_dir.join("matrix").join("session.json"));
    let env_matrix_enabled = settings.matrix.is_some();
    let mut matrix_view = settings.matrix.take().unwrap_or_else(|| MatrixSettings {
        device_name: "ytp-machine".into(),
        prefix: settings.prefix.clone(),
        cooldown: 20,
        public_url: settings.public_url.clone(),
        session_file: session_file.clone(),
        ..Default::default()
    });
    if matrix_view.device_name.is_empty() {
        matrix_view.device_name = "ytp-machine".into();
    }
    matrix_view.public_url = settings.public_url.clone();
    matrix_view.session_file = session_file;

    let matrix_enabled = if let Some(mo) = &cfg.matrix {
        if mo.prefix.is_none() && matrix_view.prefix == env_prefix {
            matrix_view.prefix = settings.prefix.clone();
        }
        if let Some(v) = mo.homeserver.as_deref() {
            matrix_view.homeserver = v.trim().trim_end_matches('/').to_string();
        }
        if let Some(v) = mo.user.as_deref() {
            matrix_view.user = v.trim().to_string();
        }
        if let Some(v) = &mo.password {
            matrix_view.password = v.clone();
        }
        if let Some(v) = &mo.token {
            matrix_view.token = v.clone();
        }
        if let Some(v) = mo.device_name.as_deref().map(str::trim) {
            matrix_view.device_name = if v.is_empty() {
                "ytp-machine".into()
            } else {
                v.to_string()
            };
        }
        if let Some(v) = mo.prefix.as_deref().map(str::trim) {
            matrix_view.prefix = if v.is_empty() {
                settings.prefix.clone()
            } else {
                v.to_string()
            };
        }
        if let Some(rooms) = &mo.rooms {
            matrix_view.rooms = rooms
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Some(users) = &mo.users {
            matrix_view.users = normalize_matrix_users(users.clone());
        }
        if let Some(admins) = &mo.admins {
            matrix_view.admins = normalize_matrix_users(admins.clone());
        }
        if let Some(cooldown) = mo.cooldown_secs {
            matrix_view.cooldown = cooldown;
        }
        match mo.enabled {
            Some(b) => b,
            None => env_matrix_enabled || mo.has_fields(),
        }
    } else {
        env_matrix_enabled
    };
    settings.matrix = if matrix_enabled {
        Some(matrix_view.clone())
    } else {
        None
    };

    let env_discord_enabled = settings.discord.is_some();
    let mut discord_view = settings.discord.take().unwrap_or_else(|| DiscordSettings {
        prefix: settings.prefix.clone(),
        ..Default::default()
    });
    let discord_enabled = if let Some(d_o) = &cfg.discord {
        if d_o.prefix.is_none() && discord_view.prefix == env_prefix {
            discord_view.prefix = settings.prefix.clone();
        }
        if let Some(v) = &d_o.token {
            discord_view.token = v.clone();
        }
        if let Some(v) = d_o.prefix.as_deref().map(str::trim) {
            discord_view.prefix = if v.is_empty() {
                settings.prefix.clone()
            } else {
                v.to_string()
            };
        }
        if let Some(v) = d_o.prefix_commands {
            discord_view.prefix_commands = v;
        }
        if let Some(v) = d_o.message_content {
            discord_view.message_content = v;
        }
        if let Some(v) = d_o.user_install {
            discord_view.user_install = v;
        }
        if discord_view.prefix_commands {
            discord_view.message_content = true;
        }
        if let Some(guilds) = &d_o.guilds {
            discord_view.guilds = guilds.iter().map(u64::to_string).collect();
        }
        if let Some(channels) = &d_o.channels {
            discord_view.channels = channels.iter().map(u64::to_string).collect();
        }
        if let Some(users) = &d_o.users {
            discord_view.users = users.iter().map(u64::to_string).collect();
        }
        if let Some(roles) = &d_o.roles {
            discord_view.roles = parse_role_mappings(roles);
        }
        match d_o.enabled {
            Some(b) => b,
            None => env_discord_enabled || d_o.has_fields(),
        }
    } else {
        env_discord_enabled
    };
    settings.discord = if discord_enabled {
        Some(discord_view.clone())
    } else {
        None
    };

    ResolvedSettings {
        settings,
        matrix_view,
        discord_view,
    }
}

pub fn load_effective_settings(data_dir: &Path) -> Settings {
    resolve_settings(data_dir).settings
}

// ── running the bots ─────────────────────────────────────────────────────────

struct Entry {
    platform: &'static str,
    enabled: bool,
    running: bool,
    status: Arc<StatusHandle>,
    detail: Value,
    abort: Option<AbortHandle>,
}

impl Entry {
    fn new(platform: &'static str) -> Self {
        Self {
            platform,
            enabled: false,
            running: false,
            status: Arc::new(StatusHandle::new()),
            detail: json!({}),
            abort: None,
        }
    }
}

/// What `GET /api/admin/bots` reports and live task handles for supervision.
pub struct BotRegistry {
    service_user: Mutex<Option<String>>,
    entries: Mutex<[Entry; 2]>,
    backend: OnceLock<Arc<ServerBackend>>,
}

impl Default for BotRegistry {
    fn default() -> Self {
        Self {
            service_user: Mutex::new(None),
            entries: Mutex::new([Entry::new("matrix"), Entry::new("discord")]),
            backend: OnceLock::new(),
        }
    }
}

impl BotRegistry {
    fn backend(&self, st: &AppState) -> Arc<ServerBackend> {
        self.backend
            .get_or_init(|| Arc::new(ServerBackend::new(st.clone())))
            .clone()
    }

    fn bots_json(&self) -> Vec<Value> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .map(|e| {
                let s = e.status.get();
                json!({
                    "platform": e.platform,
                    "enabled": e.enabled,
                    "running": e.running,
                    "connected": s.connected,
                    "last_error": s.last_error,
                    "since": s.since,
                    "detail": e.detail,
                })
            })
            .collect()
    }

    pub fn report(&self) -> Value {
        json!({
            "service_user": *self.service_user.lock().unwrap(),
            "bots": self.bots_json(),
        })
    }
}

struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Run `make()` for as long as the server lives: when it returns or panics,
/// say so and run it again after a growing pause.
async fn supervise<F, Fut>(name: &'static str, status: Arc<StatusHandle>, make: F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let mut backoff = 1u64;
    loop {
        let started = std::time::Instant::now();
        let handle = tokio::spawn(make());
        let abort_guard = AbortOnDrop(handle.abort_handle());
        match handle.await {
            Ok(()) => tracing::warn!(bot = name, "the bot task ended"),
            Err(e) => {
                tracing::error!(bot = name, error = %e, "the bot task crashed");
                status.failed(format!("crashed: {e}"));
            }
        }
        drop(abort_guard);
        if started.elapsed() > Duration::from_secs(120) {
            backoff = 1;
        }
        tokio::time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(BACKOFF_MAX_SECS);
    }
}

/// Wait for the bot's service account to exist and be usable.
async fn service_identity(
    backend: &ServerBackend,
    username: &str,
    status: &StatusHandle,
) -> AppIdentity {
    loop {
        match backend.service_identity(username).await {
            Ok(id) => return id,
            Err(e) => {
                tracing::warn!(error = %e, "chat bot waiting for its service account");
                status.failed(e.to_string());
                tokio::time::sleep(IDENTITY_RETRY).await;
            }
        }
    }
}

/// What the platform tasks share.
#[derive(Clone)]
struct Run {
    backend: Arc<ServerBackend>,
    policy: ytp_bot::BotPolicy,
    service_user: String,
    mv_max: f64,
}

fn entry_idx(platform: &str) -> Option<usize> {
    match platform {
        "matrix" => Some(0),
        "discord" => Some(1),
        _ => None,
    }
}

fn set_disabled(st: &AppState, platform: &'static str, configured: bool) {
    if configured {
        tracing::warn!(
            platform,
            "this bot is configured but this build was compiled without it"
        );
    }
    let Some(idx) = entry_idx(platform) else {
        return;
    };
    let mut g = st.bots.entries.lock().unwrap();
    let e = &mut g[idx];
    if let Some(h) = e.abort.take() {
        h.abort();
    }
    e.enabled = false;
    e.running = false;
    e.status.set(false, None);
    e.detail = json!({});
}

#[cfg(feature = "matrix")]
fn spawn_matrix(st: &AppState, settings: &Settings, run: &Run) {
    let Some(m) = settings.matrix.clone() else {
        return set_disabled(st, "matrix", false);
    };
    let status = Arc::new(StatusHandle::new());
    let detail = json!({
        "homeserver": m.homeserver,
        "user": m.user,
        "login": if m.token.is_empty() { "password" } else { "token" },
        "prefix": m.prefix,
        "rooms": m.rooms.len(),
        "users": m.users.len(),
    });
    let status_task = status.clone();
    let run = run.clone();
    let handle = tokio::spawn(async move {
        let service = service_identity(&run.backend, &run.service_user, &status_task).await;
        let supervised = status_task.clone();
        supervise("matrix", supervised, move || {
            let core = Arc::new(BotCore::new(
                run.backend.clone(),
                run.policy.clone(),
                service.clone(),
                CoreConfig {
                    prefix: m.prefix.clone(),
                    mv_max_seconds: run.mv_max,
                    ..CoreConfig::default()
                },
            ));
            ytp_bot::matrix::MatrixBot::new(m.clone(), core, status_task.clone()).run()
        })
        .await;
    });
    let mut g = st.bots.entries.lock().unwrap();
    let e = &mut g[0];
    if let Some(h) = e.abort.take() {
        h.abort();
    }
    e.enabled = true;
    e.running = true;
    e.status = status;
    e.detail = detail;
    e.abort = Some(handle.abort_handle());
}

#[cfg(not(feature = "matrix"))]
fn spawn_matrix(st: &AppState, settings: &Settings, _run: &Run) {
    set_disabled(st, "matrix", settings.matrix.is_some());
}

#[cfg(feature = "discord")]
fn spawn_discord(st: &AppState, settings: &Settings, run: &Run) {
    let Some(d) = settings.discord.clone() else {
        return set_disabled(st, "discord", false);
    };
    let status = Arc::new(StatusHandle::new());
    let detail = json!({
        "prefix": d.prefix,
        "prefix_commands": d.prefix_commands,
        "message_content_intent": d.message_content,
        "slash_user_install": d.user_install,
        "guilds": d.guilds.len(),
        "channels": d.channels.len(),
        "users": d.users.len(),
        "role_mappings": d.roles.len(),
    });
    let status_task = status.clone();
    let run = run.clone();
    let handle = tokio::spawn(async move {
        let service = service_identity(&run.backend, &run.service_user, &status_task).await;
        let supervised = status_task.clone();
        supervise("discord", supervised, move || {
            let core = Arc::new(BotCore::new(
                run.backend.clone(),
                run.policy.clone(),
                service.clone(),
                CoreConfig {
                    prefix: d.prefix.clone(),
                    mv_max_seconds: run.mv_max,
                    ..CoreConfig::default()
                },
            ));
            ytp_bot::discord::DiscordBot::new(d.clone(), core, status_task.clone()).run()
        })
        .await;
    });
    let mut g = st.bots.entries.lock().unwrap();
    let e = &mut g[1];
    if let Some(h) = e.abort.take() {
        h.abort();
    }
    e.enabled = true;
    e.running = true;
    e.status = status;
    e.detail = detail;
    e.abort = Some(handle.abort_handle());
}

#[cfg(not(feature = "discord"))]
fn spawn_discord(st: &AppState, settings: &Settings, _run: &Run) {
    set_disabled(st, "discord", settings.discord.is_some());
}

fn run_for(st: &AppState, settings: &Settings) -> Run {
    Run {
        backend: st.bots.backend(st),
        policy: settings.policy(),
        service_user: settings.service_user.clone(),
        mv_max: settings.mv_max_seconds as f64,
    }
}

pub fn stop_platform(st: &AppState, platform: &str) {
    let Some(idx) = entry_idx(platform) else {
        return;
    };
    let mut g = st.bots.entries.lock().unwrap();
    let e = &mut g[idx];
    if let Some(h) = e.abort.take() {
        h.abort();
    }
    e.running = false;
    e.status.set(false, None);
}

pub fn start_platform(st: &AppState, platform: &str) {
    stop_platform(st, platform);
    let settings = load_effective_settings(&st.config.data_dir);
    *st.bots.service_user.lock().unwrap() = Some(settings.service_user.clone());
    let run = run_for(st, &settings);
    match platform {
        "matrix" => spawn_matrix(st, &settings, &run),
        "discord" => spawn_discord(st, &settings, &run),
        _ => {}
    }
}

pub fn restart_platform(st: &AppState, platform: &str) {
    start_platform(st, platform);
}

pub fn reload_all(st: &AppState) {
    stop_platform(st, "matrix");
    stop_platform(st, "discord");
    let settings = load_effective_settings(&st.config.data_dir);
    *st.bots.service_user.lock().unwrap() = Some(settings.service_user.clone());
    if !settings.any_enabled() {
        set_disabled(st, "matrix", false);
        set_disabled(st, "discord", false);
        tracing::info!("no chat bots configured (see the README's \"Chat bots\" section)");
        return;
    }
    let run = run_for(st, &settings);
    spawn_matrix(st, &settings, &run);
    spawn_discord(st, &settings, &run);
}

/// Start the bots enabled by env + `<data_dir>/bots.json`. Returns at once;
/// the bots run as supervised background tasks.
pub fn start(st: &AppState) {
    reload_all(st);
}

// ── admin API handlers ───────────────────────────────────────────────────────

fn sorted_strings(set: &HashSet<String>) -> Vec<String> {
    let mut out: Vec<String> = set.iter().cloned().collect();
    out.sort();
    out
}

fn sorted_u64s(set: &HashSet<String>) -> Vec<u64> {
    let mut out: Vec<u64> = set
        .iter()
        .filter_map(|s| s.trim().parse::<u64>().ok())
        .collect();
    out.sort_unstable();
    out
}

fn sorted_role_mappings(map: &HashMap<String, String>) -> Vec<String> {
    let mut out: Vec<String> = map.iter().map(|(k, v)| format!("{k}={v}")).collect();
    out.sort();
    out
}

async fn build_bots_response(st: &AppState) -> ApiResult<Value> {
    let resolved = resolve_settings(&st.config.data_dir);
    *st.bots.service_user.lock().unwrap() = Some(resolved.settings.service_user.clone());

    let service_user_state = match st.auth.find_user(&resolved.settings.service_user).await? {
        Some(u) => json!({
            "exists": true,
            "disabled": u.disabled,
            "roles": u.roles,
        }),
        None => json!({
            "exists": false,
            "disabled": false,
            "roles": [],
        }),
    };

    let m = &resolved.matrix_view;
    let d = &resolved.discord_view;
    let has_session = m.session_file.as_ref().is_some_and(|p| p.exists());

    Ok(json!({
        "service_user": resolved.settings.service_user,
        "service_user_state": service_user_state,
        "bots": st.bots.bots_json(),
        "config": {
            "service_user": resolved.settings.service_user,
            "default_role": resolved.settings.default_role.as_deref().unwrap_or(""),
            "prefix": resolved.settings.prefix,
            "mv_max_seconds": resolved.settings.mv_max_seconds as f64,
            "public_url": if resolved.settings.public_url.is_empty() {
                Value::Null
            } else {
                json!(resolved.settings.public_url)
            },
            "matrix": {
                "enabled": resolved.settings.matrix.is_some(),
                "homeserver": m.homeserver,
                "user": m.user,
                "device_name": m.device_name,
                "prefix": m.prefix,
                "rooms": sorted_strings(&m.rooms),
                "users": sorted_strings(&m.users),
                "admins": sorted_strings(&m.admins),
                "cooldown_secs": m.cooldown,
                "has_password": !m.password.is_empty(),
                "has_token": !m.token.is_empty(),
                "has_session": has_session,
            },
            "discord": {
                "enabled": resolved.settings.discord.is_some(),
                "prefix": d.prefix,
                "prefix_commands": d.prefix_commands,
                "message_content": d.message_content,
                "user_install": d.user_install,
                "guilds": sorted_u64s(&d.guilds),
                "channels": sorted_u64s(&d.channels),
                "users": sorted_u64s(&d.users),
                "roles": sorted_role_mappings(&d.roles),
                "has_token": !d.token.is_empty(),
            },
        },
    }))
}

#[derive(Debug, Default)]
pub enum OptPatch<T> {
    #[default]
    Missing,
    Null,
    Value(T),
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for OptPatch<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(match Option::<T>::deserialize(deserializer)? {
            Some(v) => OptPatch::Value(v),
            None => OptPatch::Null,
        })
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum U64OrStr {
    Num(u64),
    Str(String),
}

fn deserialize_opt_u64_vec<'de, D>(deserializer: D) -> Result<Option<Vec<u64>>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(items) = Option::<Vec<U64OrStr>>::deserialize(deserializer)? else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            U64OrStr::Num(n) => out.push(n),
            U64OrStr::Str(s) => {
                let s = s.trim();
                if !s.is_empty() {
                    let n = s.parse::<u64>().map_err(serde::de::Error::custom)?;
                    out.push(n);
                }
            }
        }
    }
    Ok(Some(out))
}

#[derive(Debug, Default, Deserialize)]
pub struct MatrixConfigPatch {
    pub enabled: Option<bool>,
    pub homeserver: Option<String>,
    pub user: Option<String>,
    pub password: Option<String>,
    pub clear_password: Option<bool>,
    pub token: Option<String>,
    pub clear_token: Option<bool>,
    pub device_name: Option<String>,
    pub prefix: Option<String>,
    pub rooms: Option<Vec<String>>,
    pub users: Option<Vec<String>>,
    pub admins: Option<Vec<String>>,
    pub cooldown_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
pub struct DiscordConfigPatch {
    pub enabled: Option<bool>,
    pub token: Option<String>,
    pub clear_token: Option<bool>,
    pub prefix: Option<String>,
    pub prefix_commands: Option<bool>,
    pub message_content: Option<bool>,
    pub user_install: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_opt_u64_vec")]
    pub guilds: Option<Vec<u64>>,
    #[serde(default, deserialize_with = "deserialize_opt_u64_vec")]
    pub channels: Option<Vec<u64>>,
    #[serde(default, deserialize_with = "deserialize_opt_u64_vec")]
    pub users: Option<Vec<u64>>,
    pub roles: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
pub struct BotsConfigPatch {
    pub service_user: Option<String>,
    pub default_role: Option<String>,
    pub prefix: Option<String>,
    pub mv_max_seconds: Option<f64>,
    #[serde(default)]
    pub public_url: OptPatch<String>,
    pub matrix: Option<MatrixConfigPatch>,
    pub discord: Option<DiscordConfigPatch>,
    pub apply: Option<bool>,
}

fn apply_config_patch(cfg: &mut BotsConfigFile, patch: BotsConfigPatch) -> ApiResult<()> {
    if let Some(v) = patch.service_user {
        let t = v.trim();
        if t.is_empty() {
            cfg.service_user = None;
        } else {
            ytp_auth::store::validate_username(t)?;
            cfg.service_user = Some(t.to_string());
        }
    }
    if let Some(v) = patch.default_role {
        let t = v.trim();
        cfg.default_role = if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        };
    }
    if let Some(v) = patch.prefix {
        let t = v.trim();
        cfg.prefix = if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        };
    }
    if let Some(v) = patch.mv_max_seconds {
        if !v.is_finite() || v <= 0.0 {
            return Err(ApiError::bad_request("mv_max_seconds must be positive"));
        }
        cfg.mv_max_seconds = Some(v);
    }
    match patch.public_url {
        OptPatch::Missing => {}
        OptPatch::Null => cfg.public_url = Some(String::new()),
        OptPatch::Value(v) => {
            let t = v.trim();
            if t.is_empty() {
                cfg.public_url = Some(String::new());
            } else {
                if !t.starts_with("http://") && !t.starts_with("https://") {
                    return Err(ApiError::bad_request(
                        "public_url must start with http:// or https://",
                    ));
                }
                cfg.public_url = Some(t.trim_end_matches('/').to_string());
            }
        }
    }

    if let Some(pm) = patch.matrix {
        let m = cfg.matrix.get_or_insert_with(MatrixConfigOverride::default);
        if let Some(b) = pm.enabled {
            m.enabled = Some(b);
        }
        if let Some(v) = pm.homeserver {
            let t = v.trim().trim_end_matches('/');
            if !t.is_empty() && !t.starts_with("http://") && !t.starts_with("https://") {
                return Err(ApiError::bad_request(
                    "matrix.homeserver must start with http:// or https://",
                ));
            }
            m.homeserver = Some(t.to_string());
        }
        if let Some(v) = pm.user {
            m.user = Some(v.trim().to_string());
        }
        if pm.clear_password == Some(true) {
            m.password = Some(String::new());
        } else if let Some(p) = pm.password.filter(|s| !s.is_empty()) {
            m.password = Some(p);
        }
        if pm.clear_token == Some(true) {
            m.token = Some(String::new());
        } else if let Some(t) = pm.token.filter(|s| !s.is_empty()) {
            m.token = Some(t);
        }
        if let Some(v) = pm.device_name {
            let t = v.trim();
            m.device_name = if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            };
        }
        if let Some(v) = pm.prefix {
            let t = v.trim();
            m.prefix = if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            };
        }
        if let Some(rooms) = pm.rooms {
            m.rooms = Some(
                rooms
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
            );
        }
        if let Some(users) = pm.users {
            m.users = Some(
                users
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
            );
        }
        if let Some(admins) = pm.admins {
            m.admins = Some(
                admins
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
            );
        }
        if let Some(secs) = pm.cooldown_secs {
            m.cooldown_secs = Some(secs);
        }
    }

    if let Some(pd) = patch.discord {
        let d = cfg.discord.get_or_insert_with(DiscordConfigOverride::default);
        if let Some(b) = pd.enabled {
            d.enabled = Some(b);
        }
        if pd.clear_token == Some(true) {
            d.token = Some(String::new());
        } else if let Some(t) = pd.token.filter(|s| !s.is_empty()) {
            d.token = Some(t);
        }
        if let Some(v) = pd.prefix {
            let t = v.trim();
            d.prefix = if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            };
        }
        if let Some(b) = pd.prefix_commands {
            d.prefix_commands = Some(b);
        }
        if let Some(b) = pd.message_content {
            d.message_content = Some(b);
        }
        if let Some(b) = pd.user_install {
            d.user_install = Some(b);
        }
        if let Some(guilds) = pd.guilds {
            d.guilds = Some(guilds);
        }
        if let Some(channels) = pd.channels {
            d.channels = Some(channels);
        }
        if let Some(users) = pd.users {
            d.users = Some(users);
        }
        if let Some(roles) = pd.roles {
            let mut clean = Vec::with_capacity(roles.len());
            for r in roles {
                let t = r.trim();
                if t.is_empty() {
                    continue;
                }
                let Some((id, app_role)) = t.split_once('=') else {
                    return Err(ApiError::bad_request(
                        "discord.roles entries must be 'role_id=app_role'",
                    ));
                };
                if id.trim().is_empty() || app_role.trim().is_empty() {
                    return Err(ApiError::bad_request(
                        "discord.roles entries must have non-empty role_id and app_role",
                    ));
                }
                clean.push(format!("{}={}", id.trim(), app_role.trim()));
            }
            d.roles = Some(clean);
        }
    }
    Ok(())
}

fn validate_platform(platform: &str) -> ApiResult<&'static str> {
    match platform {
        "matrix" => Ok("matrix"),
        "discord" => Ok("discord"),
        _ => Err(ApiError::bad_request(format!(
            "unknown bot platform {platform:?} (expected 'matrix' or 'discord')"
        ))),
    }
}

/// `GET /api/admin/bots`: the state and effective config of each chat bot.
/// Never includes tokens or passwords.
pub async fn status(State(st): State<AppState>, _me: CurrentUser) -> ApiResult<Json<Value>> {
    Ok(Json(build_bots_response(&st).await?))
}

/// `PUT /api/admin/bots/config`: save `<data_dir>/bots.json` overrides and
/// optionally reload the bots live.
pub async fn update_config(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiJson(patch): ApiJson<BotsConfigPatch>,
) -> ApiResult<Json<Value>> {
    let apply = patch.apply.unwrap_or(true);
    let mut cfg = load_config_file(&st.config.data_dir);
    apply_config_patch(&mut cfg, patch)?;
    save_config_file(&st.config.data_dir, &cfg).map_err(Error::internal)?;

    if apply {
        reload_all(&st);
    }

    st.auth
        .audit(
            Some(&me.user.username),
            "admin.bots.config",
            None,
            Some(json!({
                "apply": apply,
                "matrix_enabled": cfg.matrix.as_ref().and_then(|m| m.enabled),
                "discord_enabled": cfg.discord.as_ref().and_then(|d| d.enabled),
            })),
            Some(&ip),
        )
        .await;

    Ok(Json(build_bots_response(&st).await?))
}

/// `POST /api/admin/bots/{platform}/start`
pub async fn start_handler(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath(platform): ApiPath<String>,
) -> ApiResult<Json<Value>> {
    let platform = validate_platform(&platform)?;
    start_platform(&st, platform);
    st.auth
        .audit(
            Some(&me.user.username),
            "admin.bots.start",
            Some(platform),
            None,
            Some(&ip),
        )
        .await;
    Ok(Json(build_bots_response(&st).await?))
}

/// `POST /api/admin/bots/{platform}/stop`
pub async fn stop_handler(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath(platform): ApiPath<String>,
) -> ApiResult<Json<Value>> {
    let platform = validate_platform(&platform)?;
    stop_platform(&st, platform);
    st.auth
        .audit(
            Some(&me.user.username),
            "admin.bots.stop",
            Some(platform),
            None,
            Some(&ip),
        )
        .await;
    Ok(Json(build_bots_response(&st).await?))
}

/// `POST /api/admin/bots/{platform}/restart`
pub async fn restart_handler(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
    ApiPath(platform): ApiPath<String>,
) -> ApiResult<Json<Value>> {
    let platform = validate_platform(&platform)?;
    restart_platform(&st, platform);
    st.auth
        .audit(
            Some(&me.user.username),
            "admin.bots.restart",
            Some(platform),
            None,
            Some(&ip),
        )
        .await;
    Ok(Json(build_bots_response(&st).await?))
}

/// `POST /api/admin/bots/service-user`: create the configured service user
/// with a random 32-char password and `["creator"]` role (or re-enable if disabled).
pub async fn ensure_service_user(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    me: CurrentUser,
) -> ApiResult<Json<Value>> {
    let settings = load_effective_settings(&st.config.data_dir);
    let username = settings.service_user.trim().to_string();
    ytp_auth::store::validate_username(&username)?;

    match st.auth.find_user(&username).await? {
        None => {
            let password: String = rand::thread_rng()
                .sample_iter(&Alphanumeric)
                .take(32)
                .map(char::from)
                .collect();
            let user = st
                .auth
                .create_user(&username, &password, &["creator".to_string()])
                .await?;
            st.auth
                .audit(
                    Some(&me.user.username),
                    "user.create",
                    Some(&user.username),
                    Some(json!({ "roles": user.roles, "service_user": true })),
                    Some(&ip),
                )
                .await;
        }
        Some(existing) if existing.disabled => {
            let user = st
                .auth
                .update_user(existing.id, None, Some(false), None)
                .await?;
            st.auth
                .audit(
                    Some(&me.user.username),
                    "user.update",
                    Some(&user.username),
                    Some(json!({ "disabled": false, "service_user": true })),
                    Some(&ip),
                )
                .await;
        }
        Some(_) => {}
    }

    Ok(Json(build_bots_response(&st).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_and_merge_semantics() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = BotsConfigFile::default();
        let patch: BotsConfigPatch = serde_json::from_value(json!({
            "service_user": "bot_svc",
            "default_role": "creator",
            "prefix": "!",
            "mv_max_seconds": 60.0,
            "public_url": "https://ytp.example.org/",
            "matrix": {
                "enabled": true,
                "homeserver": "https://matrix.example.org/",
                "user": "@ytp:example.org",
                "password": "pw1",
                "token": "tok1",
                "rooms": ["!r1:example.org"],
                "users": ["alice:example.org"],
                "admins": ["@bob:example.org"],
                "cooldown_secs": 5
            },
            "discord": {
                "enabled": true,
                "token": "disc1",
                "prefix_commands": true,
                "user_install": false,
                "guilds": [111, "222"],
                "channels": [333],
                "users": [444],
                "roles": ["555=creator"]
            }
        }))
        .unwrap();

        apply_config_patch(&mut cfg, patch).unwrap();
        save_config_file(dir.path(), &cfg).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("bots.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let s = load_effective_settings(dir.path());
        assert_eq!(s.service_user, "bot_svc");
        assert_eq!(s.default_role.as_deref(), Some("creator"));
        assert_eq!(s.prefix, "!");
        assert_eq!(s.mv_max_seconds, 60);
        assert_eq!(s.public_url, "https://ytp.example.org");

        let m = s.matrix.expect("matrix enabled");
        assert_eq!(m.homeserver, "https://matrix.example.org");
        assert_eq!(m.user, "@ytp:example.org");
        assert_eq!(m.password, "pw1");
        assert_eq!(m.token, "tok1");
        assert_eq!(m.prefix, "!");
        assert!(m.users.contains("@alice:example.org"));
        assert!(m.admins.contains("@bob:example.org"));
        assert_eq!(m.cooldown, 5);
        assert_eq!(
            m.session_file,
            Some(dir.path().join("matrix").join("session.json"))
        );

        let d = s.discord.expect("discord enabled");
        assert_eq!(d.token, "disc1");
        assert!(d.prefix_commands);
        assert!(d.message_content);
        assert!(!d.user_install);
        assert!(d.guilds.contains("111"));
        assert!(d.guilds.contains("222"));
        assert_eq!(d.roles.get("555").map(String::as_str), Some("creator"));

        // Empty secrets preserve existing; clear_* clears; enabled=false disables;
        // blank default_role clears to None so it inherits service_user's roles.
        let patch2: BotsConfigPatch = serde_json::from_value(json!({
            "default_role": "",
            "public_url": null,
            "matrix": {
                "enabled": false,
                "password": "",
                "clear_token": true
            },
            "discord": {
                "token": ""
            }
        }))
        .unwrap();
        apply_config_patch(&mut cfg, patch2).unwrap();
        assert_eq!(cfg.default_role, None);
        save_config_file(dir.path(), &cfg).unwrap();

        let resolved = resolve_settings(dir.path());
        assert_eq!(resolved.settings.default_role, None);
        assert_eq!(resolved.settings.public_url, "");
        assert!(resolved.settings.matrix.is_none());
        assert_eq!(resolved.matrix_view.password, "pw1");
        assert_eq!(resolved.matrix_view.token, "");
        assert_eq!(resolved.discord_view.token, "disc1");
    }

    #[tokio::test]
    async fn admin_bots_api_lifecycle_and_permissions() {
        use axum::body::Body;
        use axum::http::{header, Method, Request, StatusCode};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let dir = tempfile::tempdir().unwrap();
        let st = AppState::new(crate::Config::new(dir.path().join("data")))
            .await
            .unwrap();
        let router = crate::app(st.clone());

        let make_token = |user: ytp_auth::User, perms: Vec<Permission>| {
            let auth = st.auth.clone();
            async move {
                let (permissions, quota) = auth.grants(&user.roles).await.unwrap();
                let principal = Principal {
                    user,
                    permissions,
                    quota,
                    credential: Credential::Token { id: 0 },
                };
                auth.create_token(&principal, "test", &perms, None)
                    .await
                    .unwrap()
                    .1
            }
        };

        let admin = st
            .auth
            .create_user("admin", "admin-pw-1234", &["admin".to_string()])
            .await
            .unwrap();
        let admin_tok = make_token(
            admin,
            vec![Permission::SettingsManage, Permission::UsersManage],
        )
        .await;

        let guest = st
            .auth
            .create_user("guest_u", "guest-pw-1234", &["guest".to_string()])
            .await
            .unwrap();
        let guest_tok = make_token(guest, vec![Permission::CorpusRead]).await;

        let settings_only = st
            .auth
            .create_user("set_u", "set-pw-123456", &["admin".to_string()])
            .await
            .unwrap();
        let settings_only_tok =
            make_token(settings_only, vec![Permission::SettingsManage]).await;

        let send = |method: Method, path: &str, tok: Option<&str>, body: Option<Value>| {
            let app = router.clone();
            let path = path.to_string();
            let tok = tok.map(str::to_string);
            async move {
                let mut builder = Request::builder().method(method).uri(path);
                if let Some(t) = tok {
                    builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
                }
                let req = if let Some(b) = body {
                    builder
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(serde_json::to_vec(&b).unwrap()))
                        .unwrap()
                } else {
                    builder.body(Body::empty()).unwrap()
                };
                let resp = app.oneshot(req).await.unwrap();
                let status = resp.status();
                let bytes = resp.into_body().collect().await.unwrap().to_bytes();
                let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                (status, v)
            }
        };

        // 1. Auth/perm checks.
        let (sc, _) = send(Method::GET, "/api/admin/bots", None, None).await;
        assert_eq!(sc, StatusCode::UNAUTHORIZED);
        let (sc, _) = send(Method::GET, "/api/admin/bots", Some(&guest_tok), None).await;
        assert_eq!(sc, StatusCode::FORBIDDEN);
        let (sc, _) = send(
            Method::POST,
            "/api/admin/bots/service-user",
            Some(&settings_only_tok),
            None,
        )
        .await;
        assert_eq!(sc, StatusCode::FORBIDDEN);

        // 2. Initial GET /api/admin/bots shape.
        let (sc, body) = send(Method::GET, "/api/admin/bots", Some(&admin_tok), None).await;
        assert_eq!(sc, StatusCode::OK, "{body:?}");
        assert_eq!(body["service_user"], "bot");
        assert_eq!(body["config"]["default_role"], "");
        assert_eq!(body["service_user_state"]["exists"], false);
        assert_eq!(body["bots"].as_array().unwrap().len(), 2);
        assert_eq!(body["config"]["matrix"]["enabled"], false);
        assert_eq!(body["config"]["discord"]["enabled"], false);

        // 3. Create service user.
        let (sc, body) = send(
            Method::POST,
            "/api/admin/bots/service-user",
            Some(&admin_tok),
            None,
        )
        .await;
        assert_eq!(sc, StatusCode::OK, "{body:?}");
        assert_eq!(body["service_user_state"]["exists"], true);
        assert_eq!(body["service_user_state"]["disabled"], false);
        assert_eq!(body["service_user_state"]["roles"], json!(["creator"]));

        // Disable and re-enable via endpoint.
        let bot_user = st.auth.find_user("bot").await.unwrap().unwrap();
        st.auth
            .update_user(bot_user.id, None, Some(true), None)
            .await
            .unwrap();
        let (sc, body) = send(
            Method::POST,
            "/api/admin/bots/service-user",
            Some(&admin_tok),
            None,
        )
        .await;
        assert_eq!(sc, StatusCode::OK, "{body:?}");
        assert_eq!(body["service_user_state"]["disabled"], false);

        // 4. PUT /api/admin/bots/config saves bots.json and reloads live.
        let (sc, body) = send(
            Method::PUT,
            "/api/admin/bots/config",
            Some(&admin_tok),
            Some(json!({
                "default_role": "editor",
                "prefix": "!",
                "mv_max_seconds": 90.0,
                "matrix": {
                    "enabled": true,
                    "homeserver": "http://127.0.0.1:9",
                    "user": "@bot:local",
                    "token": "secret-matrix-token"
                }
            })),
        )
        .await;
        assert_eq!(sc, StatusCode::OK, "{body:?}");
        assert_eq!(body["config"]["default_role"], "editor");
        assert_eq!(body["config"]["prefix"], "!");
        assert_eq!(body["config"]["mv_max_seconds"], 90.0);
        assert_eq!(body["config"]["matrix"]["enabled"], true);
        assert_eq!(body["config"]["matrix"]["has_token"], true);
        assert!(!body.to_string().contains("secret-matrix-token"));
        assert!(st.config.data_dir.join("bots.json").exists());
        assert_eq!(body["bots"][0]["platform"], "matrix");
        assert_eq!(body["bots"][0]["enabled"], true);
        assert_eq!(body["bots"][0]["running"], true);

        // Blank default_role clears back to "" (None) so bots inherit service_user's roles.
        let (sc, body) = send(
            Method::PUT,
            "/api/admin/bots/config",
            Some(&admin_tok),
            Some(json!({
                "default_role": "",
                "apply": false
            })),
        )
        .await;
        assert_eq!(sc, StatusCode::OK, "{body:?}");
        assert_eq!(body["config"]["default_role"], "");

        // 5. Stop, restart, invalid platform.
        let (sc, body) = send(
            Method::POST,
            "/api/admin/bots/matrix/stop",
            Some(&admin_tok),
            None,
        )
        .await;
        assert_eq!(sc, StatusCode::OK, "{body:?}");
        assert_eq!(body["bots"][0]["running"], false);
        assert_eq!(body["bots"][0]["connected"], false);
        assert!(body["bots"][0]["last_error"].is_null());

        let (sc, body) = send(
            Method::POST,
            "/api/admin/bots/matrix/restart",
            Some(&admin_tok),
            None,
        )
        .await;
        assert_eq!(sc, StatusCode::OK, "{body:?}");
        assert_eq!(body["bots"][0]["running"], true);

        // Clean up background task.
        stop_platform(&st, "matrix");

        let (sc, _) = send(
            Method::POST,
            "/api/admin/bots/irc/start",
            Some(&admin_tok),
            None,
        )
        .await;
        assert_eq!(sc, StatusCode::BAD_REQUEST);

        // Verify audit entries exist.
        let audits = st.auth.list_audit(20, None).await.unwrap();
        assert!(audits.iter().any(|a| a.action == "admin.bots.config"));
        assert!(audits.iter().any(|a| a.action == "admin.bots.stop"));
        assert!(audits.iter().any(|a| a.action == "admin.bots.restart"));
        assert!(audits.iter().any(|a| a.action == "user.create"));
    }

    #[tokio::test]
    async fn unset_default_role_inherits_service_user_roles_from_backend() {
        let dir = tempfile::tempdir().unwrap();
        let st = AppState::new(crate::Config::new(dir.path().join("data")))
            .await
            .unwrap();
        st.auth
            .create_user("bot", "bot-pw-123456", &["creator".to_string()])
            .await
            .unwrap();

        let backend = ServerBackend::new(st.clone());
        let service = backend.service_identity("bot").await.unwrap();
        assert_eq!(service.roles, vec!["creator"]);

        let mut settings = Settings::default();
        settings.service_user = "bot".into();
        let policy = settings.policy();
        assert_eq!(policy.default_role, None);
        assert_eq!(policy.matrix_roles(&service.roles), vec!["creator"]);
        assert_eq!(policy.discord_roles(&[], &service.roles), vec!["creator"]);

        let (perms, _) = backend
            .grants(&policy.discord_roles(&[], &service.roles))
            .await
            .unwrap();
        assert!(perms.contains(&Permission::GenerateYtpmv));
        assert!(perms.contains(&Permission::ExportRender));
    }
}