//! The platform-agnostic bot: parse a message, decide whether this person may
//! ask for that, run the server job while editing a status message, then hand
//! the encoded video back to the chat network.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{json, Map, Value};
use ytp_auth::{Permission, Throttle, Throttled};

use crate::backend::{
    AppIdentity, BotBackend, BotResult, FinishedJob, JobProgress, MidiFile, MidiRef, PartChoice,
    SongInfo,
};
use crate::commands::{
    help_text, match_part, parse, Command, CommandName, PartInfo, DEFAULT_PREFIX,
};
use crate::error::BotError;
use crate::policy::BotPolicy;
use crate::transport::{ChatEvent, ChatTransport, Platform};

const MAX_MIDI_EVENTS: usize = 500;
const MAX_ROOMS: usize = 256;
const MAX_IN_FLIGHT: usize = 32;

/// Limits that are not about permissions.
#[derive(Debug, Clone)]
pub struct CoreConfig {
    pub prefix: String,
    /// Longest song a chat command may make, in seconds.
    pub mv_max_seconds: f64,
    pub max_in_flight: usize,
    /// Optional per-user cooldown (in seconds) between heavy non-info requests.
    pub cooldown: Option<u64>,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            prefix: DEFAULT_PREFIX.to_string(),
            mv_max_seconds: 120.0,
            max_in_flight: MAX_IN_FLIGHT,
            cooldown: None,
        }
    }
}

#[derive(Default)]
struct MidiMemory {
    by_event: HashMap<String, MidiRef>,
    by_room: HashMap<String, MidiRef>,
    order: VecDeque<String>,
}

impl MidiMemory {
    fn remember_event(&mut self, event_id: &str, midi: MidiRef) {
        self.by_event.insert(event_id.to_string(), midi);
        self.order.push_back(event_id.to_string());
        while self.order.len() > MAX_MIDI_EVENTS {
            if let Some(old) = self.order.pop_front() {
                self.by_event.remove(&old);
            }
        }
    }

    fn remember(&mut self, room: &str, event_id: &str, midi: MidiRef) {
        self.remember_event(event_id, midi.clone());
        self.by_room.insert(room.to_string(), midi);
        if self.by_room.len() > MAX_ROOMS {
            if let Some(old) = self.by_room.keys().next().cloned() {
                self.by_room.remove(&old);
            }
        }
    }

    fn by_event(&self, event_id: &str) -> Option<MidiRef> {
        self.by_event.get(event_id).cloned()
    }

    fn by_room(&self, room: &str) -> Option<MidiRef> {
        self.by_room.get(room).cloned()
    }
}

pub struct BotCore {
    backend: Arc<dyn BotBackend>,
    policy: BotPolicy,
    service: AppIdentity,
    config: CoreConfig,
    throttle: Throttle,
    cooldown: Mutex<Option<u64>>,
    last_request: Mutex<HashMap<String, Instant>>,
    midi: Mutex<MidiMemory>,
    busy: Mutex<HashSet<String>>,
    /// Per-user voice overrides (`"Platform:user_id" -> voice name`). Users
    /// without one use the server's active voice. In memory only, reset on
    /// restart. Switching your own voice needs no special permission.
    voice: Mutex<HashMap<String, String>>,
}

impl BotCore {
    pub fn new(
        backend: Arc<dyn BotBackend>,
        policy: BotPolicy,
        service: AppIdentity,
        config: CoreConfig,
    ) -> Self {
        let cooldown = config.cooldown;
        Self {
            backend,
            policy,
            service,
            config,
            throttle: Throttle::default(),
            cooldown: Mutex::new(cooldown),
            last_request: Mutex::new(HashMap::new()),
            midi: Mutex::new(MidiMemory::default()),
            busy: Mutex::new(HashSet::new()),
            voice: Mutex::new(HashMap::new()),
        }
    }

    /// Update the per-user heavy-command cooldown in seconds (`None` disables).
    pub fn set_cooldown(&self, secs: Option<u64>) {
        *self.cooldown.lock().unwrap() = secs;
    }

    pub fn prefix(&self) -> &str {
        &self.config.prefix
    }

    pub fn policy(&self) -> &BotPolicy {
        &self.policy
    }

    /// The voices the bot could switch to, for autocomplete.
    pub async fn voice_names(&self) -> BotResult<Vec<String>> {
        Ok(self
            .backend
            .list_voices()
            .await?
            .into_iter()
            .map(|v| v.name)
            .collect())
    }

    fn user_key(event: &ChatEvent) -> String {
        format!("{:?}:{}", event.platform, event.user_id)
    }

    /// The voice this user speaks with: their own override if they switched,
    /// else the server's active voice (or the first installed). The same
    /// choice follows them across rooms, channels and DMs on this platform.
    async fn voice_for(&self, event: &ChatEvent) -> Option<String> {
        if let Some(v) = self
            .voice
            .lock()
            .unwrap()
            .get(&Self::user_key(event))
            .cloned()
        {
            return Some(v);
        }
        let voices = self.backend.list_voices().await.ok()?;
        voices
            .iter()
            .find(|v| v.active)
            .or_else(|| voices.first())
            .map(|v| v.name.clone())
    }

    /// Handle one chat message. Errors that the person should see are sent as
    /// replies; nothing here is allowed to bring the adapter down.
    pub async fn handle(&self, event: ChatEvent, transport: &dyn ChatTransport) {
        self.handle_with_prefix(event, transport, &self.config.prefix)
            .await;
    }

    /// Handle one chat message while formatting help/usage hints with
    /// `display_prefix` (for example `"/ytp"` for Discord slash commands).
    pub async fn handle_with_prefix(
        &self,
        event: ChatEvent,
        transport: &dyn ChatTransport,
        display_prefix: &str,
    ) {
        // Nothing from outside the allow-list is looked at, not even a MIDI
        // file someone else might later ask to be used.
        let allowed = match event.platform {
            Platform::Matrix => self.policy.matrix_allowed(&event.user_id, &event.room),
            Platform::Discord => self.policy.discord_allowed(
                &event.user_id,
                event.guild.as_deref(),
                &event.room,
            ),
        };
        if !allowed {
            tracing::debug!(user = %event.user_id, room = %event.room, "ignoring a message from outside the allow-list");
            return;
        }

        if let (Some(event_id), Some(midi)) = (event.event_id.as_deref(), event.midi.as_ref()) {
            self.midi
                .lock()
                .unwrap()
                .remember(&event.room, event_id, midi.clone());
        }

        let Some(cmd) = parse(&event.text, &self.config.prefix, event.direct) else {
            return;
        };

        match cmd.name {
            CommandName::Help => {
                let extra = if cmd.errors.is_empty() {
                    String::new()
                } else {
                    format!("\n{}", cmd.errors.join("; "))
                };
                self.reply(
                    transport,
                    &event,
                    &format!("{}{extra}", help_text(display_prefix)),
                )
                .await;
                return;
            }
            CommandName::Unknown => {
                self.reply(
                    transport,
                    &event,
                    &format!(
                        "I don't know {:?} — try {} help",
                        cmd.text, display_prefix
                    ),
                )
                .await;
                return;
            }
            _ => {}
        }

        let effective_service_roles = match self.backend.service_identity(&self.service.username).await
        {
            Ok(id) => id.roles,
            Err(e) => {
                tracing::debug!(
                    error = %e,
                    user = %self.service.username,
                    "could not refresh service user roles; using cached"
                );
                self.service.roles.clone()
            }
        };
        let roles = match event.platform {
            Platform::Matrix => self.policy.matrix_roles(&effective_service_roles),
            Platform::Discord => self
                .policy
                .discord_roles(&event.role_ids, &effective_service_roles),
        };
        let (permissions, quota) = match self.backend.grants(&roles).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "could not resolve a chat user's roles");
                self.reply(
                    transport,
                    &event,
                    "❌ The bot isn't set up right (its roles could not be read). It's in the log.",
                )
                .await;
                return;
            }
        };

        if let Some(needed) = self.needed_permissions(&cmd) {
            for p in needed {
                if !permissions.contains(&p) {
                    self.reply(
                        transport,
                        &event,
                        &format!("❌ You don't have permission to do that (missing {p})."),
                    )
                    .await;
                    return;
                }
            }
        }

        let heavy = matches!(
            cmd.name,
            CommandName::Say | CommandName::Mv | CommandName::Info
        );
        let user_key = format!("chat:{}", event.user_id);
        if heavy {
            // Decide under the lock, but reply outside it: the lock must not be
            // held across the awaits below.
            let (over_limit, already_running) = {
                let mut busy = self.busy.lock().unwrap();
                if busy.len() >= self.config.max_in_flight {
                    (true, false)
                } else {
                    (false, !busy.insert(user_key.clone()))
                }
            };
            if over_limit {
                self.reply(
                    transport,
                    &event,
                    "Too many requests are in flight — try again shortly.",
                )
                .await;
                return;
            }
            if already_running {
                self.reply(
                    transport,
                    &event,
                    "Still working on your last one — hang on.",
                )
                .await;
                return;
            }
            // `mv info` only reads and uploads a MIDI file, which the server
            // does not count as a request either.
            if cmd.name != CommandName::Info {
                let cooldown = *self.cooldown.lock().unwrap();
                if let Some(cd) = cooldown {
                    if cd > 0 {
                        let wait = {
                            let last = self.last_request.lock().unwrap();
                            last.get(&user_key).and_then(|at| {
                                let elapsed = at.elapsed().as_secs_f64();
                                if elapsed < cd as f64 {
                                    Some((cd as f64 - elapsed).ceil().max(1.0) as u64)
                                } else {
                                    None
                                }
                            })
                        };
                        if let Some(secs) = wait {
                            self.busy.lock().unwrap().remove(&user_key);
                            self.reply(transport, &event, &format!("❌ Give it {secs}s."))
                                .await;
                            return;
                        }
                    }
                }
                match self.throttle.take_key(&user_key, quota.requests_per_minute) {
                    Ok(()) => {
                        self.last_request
                            .lock()
                            .unwrap()
                            .insert(user_key.clone(), Instant::now());
                    }
                    Err(Throttled::Off) => {
                        self.busy.lock().unwrap().remove(&user_key);
                        self.reply(
                            transport,
                            &event,
                            "❌ Your role may not make these requests.",
                        )
                        .await;
                        return;
                    }
                    Err(Throttled::Wait(secs)) => {
                        self.busy.lock().unwrap().remove(&user_key);
                        self.reply(transport, &event, &format!("❌ Give it {secs}s."))
                            .await;
                        return;
                    }
                }
            }
            if let Some(id) = event.event_id.as_deref() {
                transport.react(&event.room, id, "👀").await;
            }
        }

        let result = match cmd.name {
            CommandName::Say => self.cmd_say(&event, &cmd, transport).await,
            CommandName::Mv => self.cmd_mv(&event, &cmd, transport).await,
            CommandName::Info => self.cmd_info(&event, display_prefix, transport).await,
            CommandName::Voices => self.cmd_voices(&event, display_prefix, transport).await,
            CommandName::Voice => self.cmd_voice(&event, &cmd, transport).await,
            CommandName::Queue => self.cmd_queue(&event, transport).await,
            CommandName::Help | CommandName::Unknown => Ok(()),
        };

        if heavy {
            self.busy.lock().unwrap().remove(&user_key);
        }
        if let Err(e) = result {
            match e {
                BotError::User(msg) => self.reply(transport, &event, &format!("❌ {msg}")).await,
                BotError::Internal(msg) => {
                    tracing::warn!(error = %msg, command = cmd.name.as_str(), "a bot command failed");
                    self.reply(transport, &event, "❌ Something broke. It's in the log.")
                        .await;
                }
            }
        }
    }

    fn needed_permissions(&self, cmd: &Command) -> Option<Vec<Permission>> {
        match cmd.name {
            CommandName::Say => Some(vec![Permission::GenerateYtp]),
            CommandName::Mv => Some(vec![Permission::GenerateYtpmv, Permission::ExportRender]),
            CommandName::Info => Some(vec![Permission::GenerateYtpmv]),
            CommandName::Voices => Some(vec![Permission::CorpusRead]),
            // `voice` only changes the caller's own voice; no permission needed.
            _ => None,
        }
    }

    async fn reply(&self, transport: &dyn ChatTransport, event: &ChatEvent, text: &str) {
        if let Err(e) = transport
            .send(&event.room, text, event.event_id.as_deref())
            .await
        {
            tracing::warn!(error = %e, room = %event.room, "could not send a chat reply");
        }
    }

    async fn midi_for(
        &self,
        event: &ChatEvent,
        transport: &dyn ChatTransport,
    ) -> BotResult<MidiFile> {
        let mut found = if let Some(reply_id) = event.reply_to.as_deref() {
            self.midi.lock().unwrap().by_event(reply_id)
        } else {
            None
        };
        if found.is_none() {
            if let Some(reply_id) = event.reply_to.as_deref() {
                if let Some(m) = transport.lookup_midi(&event.room, reply_id).await {
                    self.midi.lock().unwrap().remember_event(reply_id, m.clone());
                    found = Some(m);
                }
            }
        }
        if found.is_none() {
            found = self.midi.lock().unwrap().by_room(&event.room);
        }
        let Some(midi) = found else {
            return Err(BotError::user(
                "Post a MIDI file here first (or reply to one), then ask again.",
            ));
        };
        transport.fetch_midi(&midi).await
    }

    async fn cmd_say(
        &self,
        event: &ChatEvent,
        cmd: &Command,
        transport: &dyn ChatTransport,
    ) -> BotResult<()> {
        let status = transport
            .send(
                &event.room,
                &format!("⏳ saying: {}", truncate(&cmd.text, 80)),
                event.event_id.as_deref(),
            )
            .await
            .ok();
        let voice = self.voice_for(event).await;
        let job = self
            .backend
            .start_ytp(&self.service, &cmd.text, cmd.subtitles, voice.as_deref())
            .await?;
        let done = self
            .wait(&job, &event.room, status.as_deref(), "saying it", transport)
            .await?;
        let missing = done
            .report
            .get("missing")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let note = if missing.is_empty() {
            String::new()
        } else {
            format!(" (couldn't say: {missing})")
        };
        self.upload(&done.job_id, event, &format!("{}{note}", cmd.text), transport)
            .await?;
        if let Some(id) = &status {
            let _ = transport
                .edit(&event.room, id, &format!("✅ said it{note}"))
                .await;
        }
        Ok(())
    }

    async fn cmd_mv(
        &self,
        event: &ChatEvent,
        cmd: &Command,
        transport: &dyn ChatTransport,
    ) -> BotResult<()> {
        if !cmd.errors.is_empty() {
            self.reply(
                transport,
                event,
                &format!("Didn't understand: {}", cmd.errors.join("; ")),
            )
            .await;
            return Ok(());
        }
        let midi = self.midi_for(event, transport).await?;
        let voice = self.voice_for(event).await;
        let song = self
            .backend
            .ytpmv_info(&self.service, &midi, voice.as_deref())
            .await?;
        let parts_info: Vec<PartInfo> = song
            .parts
            .iter()
            .map(|p| PartInfo {
                id: p.id.clone(),
                name: p.name.clone(),
                role: p.role.clone(),
                instrument: p.instrument.clone(),
            })
            .collect();
        let mut parts = Vec::new();
        let mut unknown = Vec::new();
        for (name, settings) in &cmd.parts {
            match match_part(name, &parts_info) {
                Some(p) => parts.push(PartChoice {
                    id: p.id.clone(),
                    settings: Value::Object(settings.clone()),
                }),
                None => unknown.push(name.clone()),
            }
        }
        if !unknown.is_empty() {
            let mut roles: Vec<&str> = song
                .parts
                .iter()
                .map(|p| p.role.rsplit(':').next().unwrap_or(&p.role))
                .collect();
            roles.sort_unstable();
            roles.dedup();
            self.reply(
                transport,
                event,
                &format!(
                    "This song has no part called {}. Its parts: {}.",
                    unknown.join(", "),
                    roles.join(", ")
                ),
            )
            .await;
            return Ok(());
        }

        let mut options: Map<String, Value> = cmd.options.clone();
        let asked = options
            .get("max_seconds")
            .and_then(Value::as_f64)
            .unwrap_or(self.config.mv_max_seconds);
        options.insert(
            "max_seconds".into(),
            json!(asked.min(self.config.mv_max_seconds)),
        );
        let options = Value::Object(options);
        let title = if song.title.is_empty() {
            "the song".to_string()
        } else {
            song.title.clone()
        };
        let status = transport
            .send(
                &event.room,
                &format!("⏳ singing {title}: {}", song.description),
                event.event_id.as_deref(),
            )
            .await
            .ok();
        let job = self
            .backend
            .start_ytpmv(&self.service, &midi, &parts, &options, voice.as_deref())
            .await?;
        let done = self
            .wait(&job, &event.room, status.as_deref(), &format!("singing {title}"), transport)
            .await?;

        let words = done
            .report
            .get("parts")
            .and_then(Value::as_array)
            .map(|parts| {
                let mut out = Vec::new();
                for p in parts {
                    let text = p.get("text").and_then(Value::as_str).unwrap_or("");
                    let mute = p.get("mute").and_then(Value::as_bool).unwrap_or(false);
                    if text.is_empty() || mute {
                        continue;
                    }
                    let name = p
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("part")
                        .split(" (")
                        .next()
                        .unwrap_or("part");
                    out.push(format!("{name}: {text}"));
                }
                out.join(", ")
            })
            .unwrap_or_default();
        let caption = if words.is_empty() {
            title.clone()
        } else {
            format!("{title} — {words}")
        };
        self.upload(&done.job_id, event, &caption, transport).await?;

        let problems = done
            .report
            .get("problems")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|p| {
                        let name = p.get("name").and_then(Value::as_str).unwrap_or("a part");
                        let err = p.get("error").and_then(Value::as_str).unwrap_or("");
                        (!err.is_empty()).then(|| format!("{name}: {err}"))
                    })
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default();
        if let Some(id) = &status {
            let text = if problems.is_empty() {
                "✅ done".to_string()
            } else {
                format!("✅ done (left out {problems})")
            };
            let _ = transport.edit(&event.room, id, &text).await;
        }
        Ok(())
    }

    async fn cmd_info(
        &self,
        event: &ChatEvent,
        display_prefix: &str,
        transport: &dyn ChatTransport,
    ) -> BotResult<()> {
        let midi = self.midi_for(event, transport).await?;
        let voice = self.voice_for(event).await;
        let song = self
            .backend
            .ytpmv_info(&self.service, &midi, voice.as_deref())
            .await?;
        let text = info_text(&song, display_prefix);
        let html = format!(
            "<pre>{}</pre>",
            text.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        );
        if let Err(e) = transport
            .send_html(&event.room, &text, &html, event.event_id.as_deref())
            .await
        {
            tracing::warn!(error = %e, room = %event.room, "could not send a chat reply");
        }
        Ok(())
    }

    async fn cmd_voices(
        &self,
        event: &ChatEvent,
        display_prefix: &str,
        transport: &dyn ChatTransport,
    ) -> BotResult<()> {
        let voices = self.backend.list_voices().await?;
        let current = self.voice_for(event).await;
        let mut lines = vec!["Voices:".to_string()];
        if voices.is_empty() {
            lines.push("  (none installed)".into());
        }
        for v in &voices {
            lines.push(format!(
                "{} {} — {}",
                if current.as_deref() == Some(v.name.as_str()) {
                    "▶"
                } else {
                    " "
                },
                v.name,
                v.words
                    .map(|w| format!("{w} words"))
                    .unwrap_or_else(|| "? words".into())
            ));
        }
        let prefix = display_prefix.trim_end();
        lines.push(format!("\n{prefix} voice <name> to switch (your voice only)"));
        self.reply(transport, event, &lines.join("\n")).await;
        Ok(())
    }

    async fn cmd_voice(
        &self,
        event: &ChatEvent,
        cmd: &Command,
        transport: &dyn ChatTransport,
    ) -> BotResult<()> {
        let name = cmd.text.trim();
        // Validate against what is installed, but do not switch the server's
        // voice: the choice is this user's alone, and needs no permission.
        let voices = self.backend.list_voices().await?;
        let Some(voice) = voices.iter().find(|v| v.name == name) else {
            return Err(BotError::user(format!(
                "No voice called {name:?} is installed."
            )));
        };
        {
            let key = Self::user_key(event);
            let mut overrides = self.voice.lock().unwrap();
            if overrides.len() >= 512 && !overrides.contains_key(&key) {
                // Bound growth from many users; dropped choices fall back to
                // the server's active voice.
                overrides.clear();
            }
            overrides.insert(key, voice.name.clone());
        }
        self.reply(
            transport,
            event,
            &format!(
                "Now speaking as {}{} (your voice only).",
                voice.name,
                voice
                    .words
                    .map(|w| format!(" ({w} words)"))
                    .unwrap_or_default()
            ),
        )
        .await;
        Ok(())
    }

    async fn cmd_queue(&self, event: &ChatEvent, transport: &dyn ChatTransport) -> BotResult<()> {
        let q = self.backend.queue_status().await?;
        self.reply(
            transport,
            event,
            &format!("{} running, {} waiting.", q.running, q.queued),
        )
        .await;
        Ok(())
    }

    async fn upload(
        &self,
        job_id: &str,
        event: &ChatEvent,
        caption: &str,
        transport: &dyn ChatTransport,
    ) -> BotResult<()> {
        let preset = transport.upload_preset();
        let file = self
            .backend
            .encode_result(&self.service, job_id, &preset)
            .await?;
        let sent = transport
            .send_video_for_job(&event.room, &file, caption, event.event_id.as_deref(), job_id)
            .await;
        self.backend.release(&file).await;
        sent
    }

    /// Poll a job while keeping one chat message up to date.
    async fn wait(
        &self,
        job_id: &str,
        room: &str,
        status: Option<&str>,
        what: &str,
        transport: &dyn ChatTransport,
    ) -> BotResult<FinishedJob> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<JobProgress>();
        let on_progress = move |p: &JobProgress| {
            let _ = tx.send(p.clone());
        };
        let fut = self.backend.wait_job(job_id, &on_progress);
        tokio::pin!(fut);
        let mut last = String::new();
        let outcome = loop {
            tokio::select! {
                r = &mut fut => break r,
                Some(p) = rx.recv() => {
                    update_status(transport, room, status, what, &p, &mut last).await;
                }
            }
        };
        while let Ok(p) = rx.try_recv() {
            update_status(transport, room, status, what, &p, &mut last).await;
        }
        outcome
    }
}

async fn update_status(
    transport: &dyn ChatTransport,
    room: &str,
    status: Option<&str>,
    what: &str,
    p: &JobProgress,
    last: &mut String,
) {
    let Some(id) = status else { return };
    let text = progress_text(what, p);
    if text != *last {
        *last = text.clone();
        let _ = transport.edit(room, id, &text).await;
    }
}

fn progress_text(what: &str, p: &JobProgress) -> String {
    if p.state == "queued" {
        return format!("⏳ {what}: queued");
    }
    let stage = p
        .message
        .as_deref()
        .filter(|m| !m.is_empty())
        .unwrap_or(&p.state);
    if p.progress > 0.0 && p.progress < 1.0 {
        format!("⏳ {what}: {stage} {}%", (p.progress * 100.0).round() as i64)
    } else {
        format!("⏳ {what}: {stage}")
    }
}

fn info_text(song: &SongInfo, prefix: &str) -> String {
    let title = if song.title.is_empty() {
        "that song"
    } else {
        &song.title
    };
    let mut lines = vec![format!("🎼 {title}: {}", song.description)];
    for p in &song.parts {
        let role = p.role.rsplit(':').next().unwrap_or(&p.role);
        let octave = if p.octave != 0 {
            format!(" (octave {:+})", p.octave)
        } else {
            String::new()
        };
        lines.push(format!(
            "  • {:<8} {:<22} → {}{octave}",
            role,
            p.instrument,
            p.text.clone().unwrap_or_else(|| "—".into())
        ));
    }
    let prefix = prefix.trim_end();
    let example = if prefix.starts_with('/') {
        format!("{prefix} mv parts:lead=yeah kick=boom")
    } else {
        format!("{prefix} mv lead=yeah kick=boom")
    };
    lines.push(format!("Change one with e.g. {example}"));
    lines.join("\n")
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use async_trait::async_trait;
    use ytp_auth::Quota;

    use super::*;
    use crate::backend::{EncodedFile, QueueStatus, SongPart, Voice};

    struct RoleBackend {
        service_roles: Mutex<Vec<String>>,
        seen_roles: Mutex<Vec<Vec<String>>>,
    }

    impl RoleBackend {
        fn new(roles: Vec<String>) -> Arc<Self> {
            Arc::new(Self {
                service_roles: Mutex::new(roles),
                seen_roles: Mutex::new(Vec::new()),
            })
        }
    }

    #[async_trait]
    impl BotBackend for RoleBackend {
        async fn service_identity(&self, username: &str) -> BotResult<AppIdentity> {
            Ok(AppIdentity {
                username: username.into(),
                roles: self.service_roles.lock().unwrap().clone(),
                permissions: BTreeSet::new(),
                quota: Quota::ZERO,
            })
        }

        async fn grants(&self, roles: &[String]) -> BotResult<(BTreeSet<Permission>, Quota)> {
            self.seen_roles.lock().unwrap().push(roles.to_vec());
            let mut perms = BTreeSet::new();
            if roles.iter().any(|r| r == "creator" || r == "admin") {
                perms.insert(Permission::CorpusRead);
            }
            Ok((perms, Quota::ZERO))
        }

        async fn start_ytp(
            &self,
            _service: &AppIdentity,
            _text: &str,
            _subtitles: bool,
            _voice: Option<&str>,
        ) -> BotResult<String> {
            unreachable!()
        }

        async fn ytpmv_info(
            &self,
            _service: &AppIdentity,
            _midi: &MidiFile,
            _voice: Option<&str>,
        ) -> BotResult<SongInfo> {
            Ok(SongInfo {
                midi_id: "m1".into(),
                title: "Song".into(),
                description: "1 part".into(),
                parts: vec![SongPart {
                    id: "lead".into(),
                    name: "Lead".into(),
                    role: "lead".into(),
                    instrument: "Piano".into(),
                    text: Some("yeah".into()),
                    octave: 0,
                }],
            })
        }

        async fn start_ytpmv(
            &self,
            _service: &AppIdentity,
            _midi: &MidiFile,
            _parts: &[PartChoice],
            _options: &Value,
            _voice: Option<&str>,
        ) -> BotResult<String> {
            unreachable!()
        }

        async fn list_voices(&self) -> BotResult<Vec<Voice>> {
            Ok(vec![Voice {
                name: "test".into(),
                words: Some(10),
                active: true,
            }])
        }

        async fn switch_voice(&self, _service: &AppIdentity, _name: &str) -> BotResult<Voice> {
            unreachable!()
        }

        async fn queue_status(&self) -> BotResult<QueueStatus> {
            Ok(QueueStatus { running: 0, queued: 0 })
        }

        async fn wait_job(
            &self,
            _job_id: &str,
            _on_progress: &(dyn for<'a> Fn(&'a JobProgress) + Send + Sync),
        ) -> BotResult<FinishedJob> {
            unreachable!()
        }

        async fn encode_result(
            &self,
            _service: &AppIdentity,
            _job_id: &str,
            _preset: &str,
        ) -> BotResult<EncodedFile> {
            Ok(EncodedFile {
                path: PathBuf::from("x.mp4"),
                filename: "x.mp4".into(),
                mime: "video/mp4".into(),
                bytes: 0,
            })
        }
    }

    #[derive(Default)]
    struct CaptureTransport {
        sent: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl ChatTransport for CaptureTransport {
        fn upload_preset(&self) -> String {
            "discord-10mb".into()
        }

        async fn send(&self, _room: &str, text: &str, _reply_to: Option<&str>) -> BotResult<String> {
            self.sent.lock().unwrap().push(text.to_string());
            Ok("1".into())
        }

        async fn edit(&self, _room: &str, _message_id: &str, _text: &str) -> BotResult<()> {
            Ok(())
        }

        async fn react(&self, _room: &str, _message_id: &str, _key: &str) {}

        async fn fetch_midi(&self, _midi: &MidiRef) -> BotResult<MidiFile> {
            Ok(MidiFile {
                name: "s.mid".into(),
                bytes: vec![1, 2, 3],
            })
        }

        async fn send_video(
            &self,
            _room: &str,
            _file: &EncodedFile,
            _caption: &str,
            _reply_to: Option<&str>,
        ) -> BotResult<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn unset_default_role_inherits_and_refreshes_service_user_roles() {
        let backend = RoleBackend::new(vec!["creator".into()]);
        let service = AppIdentity {
            username: "bot".into(),
            roles: vec!["guest".into()],
            permissions: BTreeSet::new(),
            quota: Quota::ZERO,
        };
        let core = BotCore::new(
            backend.clone(),
            BotPolicy::default(),
            service,
            CoreConfig::default(),
        );
        let transport = CaptureTransport::default();
        let event = ChatEvent {
            platform: Platform::Discord,
            room: "1".into(),
            user_id: "2".into(),
            user_name: "u".into(),
            direct: false,
            text: "!ytp voices".into(),
            event_id: None,
            reply_to: None,
            midi: None,
            role_ids: Vec::new(),
            guild: Some("9".into()),
        };

        core.handle_with_prefix(event.clone(), &transport, "/ytp")
            .await;
        assert_eq!(
            backend.seen_roles.lock().unwrap().as_slice(),
            &[vec!["creator".to_string()]]
        );
        let sent = transport.sent.lock().unwrap();
        assert!(
            sent[0].contains("/ytp voice <name> to switch (your voice only)"),
            "{}",
            sent[0]
        );
        drop(sent);

        // Updating service_user roles in app.db takes effect on the next command.
        *backend.service_roles.lock().unwrap() = vec!["admin".into()];
        core.handle(event, &transport).await;
        assert_eq!(
            backend.seen_roles.lock().unwrap().last().unwrap().as_slice(),
            &["admin".to_string()]
        );
        let sent = transport.sent.lock().unwrap();
        assert!(
            sent[1].contains("!ytp voice <name> to switch (your voice only)"),
            "{}",
            sent[1]
        );
    }

    #[test]
    fn info_text_formats_slash_and_prefix_examples() {
        let song = SongInfo {
            midi_id: "m1".into(),
            title: "Test".into(),
            description: "1 part".into(),
            parts: Vec::new(),
        };
        assert!(info_text(&song, "/ytp").contains("/ytp mv parts:lead=yeah kick=boom"));
        assert!(info_text(&song, "!ytp").contains("!ytp mv lead=yeah kick=boom"));
    }
}
