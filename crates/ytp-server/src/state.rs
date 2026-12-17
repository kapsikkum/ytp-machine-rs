use std::collections::{HashMap, VecDeque};
use std::ops::Deref;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Mutex};
use ytp_auth::{secret, AuthStore, LoginLimiter};
use ytp_core::{Event, Result};
use ytp_corpus::{CorpusStore, Limits};

use ytp_media::{ClipCache, FfmpegRenderer, Renderer};

use crate::jobs::Jobs;
use crate::throttle::Throttle;
use crate::Config;

/// Runtime-adjustable admin settings (`GET|PATCH /api/admin/settings`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeSettings {
    pub encoder: String,
    pub encode_workers: usize,
    pub clip_cache_mb: u64,
}

/// Bounded in-memory LRU cache for decoded mono 16 kHz waveform PCM slices,
/// keyed by `(corpus, source_id, mtime_secs, start_ms, duration_ms)`.
pub struct WaveformCache {
    inner: std::sync::Mutex<WaveformCacheInner>,
    max_entries: usize,
}

struct WaveformCacheInner {
    map: HashMap<WaveformKey, Arc<Vec<f32>>>,
    order: VecDeque<WaveformKey>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WaveformKey {
    pub corpus: String,
    pub source_id: i64,
    pub mtime_secs: u64,
    pub start_ms: u64,
    pub duration_ms: u64,
}

impl WaveformCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            inner: std::sync::Mutex::new(WaveformCacheInner {
                map: HashMap::new(),
                order: VecDeque::new(),
            }),
            max_entries: max_entries.max(1),
        }
    }

    pub fn get(&self, key: &WaveformKey) -> Option<Arc<Vec<f32>>> {
        let mut g = self.inner.lock().unwrap();
        let val = g.map.get(key)?.clone();
        g.order.retain(|k| k != key);
        g.order.push_back(key.clone());
        Some(val)
    }

    pub fn insert(&self, key: WaveformKey, samples: Arc<Vec<f32>>) {
        let mut g = self.inner.lock().unwrap();
        if g.map.contains_key(&key) {
            g.order.retain(|k| k != &key);
        } else if g.map.len() >= self.max_entries {
            if let Some(old) = g.order.pop_front() {
                g.map.remove(&old);
            }
        }
        g.order.push_back(key.clone());
        g.map.insert(key, samples);
    }

    pub fn clear(&self) {
        let mut g = self.inner.lock().unwrap();
        g.map.clear();
        g.order.clear();
    }
}

pub struct Inner {
    pub config: Config,
    pub auth: AuthStore,
    pub corpora: CorpusStore,
    pub limiter: LoginLimiter,
    /// Per-user `requests_per_minute` on the job-creating endpoints.
    pub throttle: Throttle,
    /// One-time first-run token; `Some` only while no user exists.
    pub setup_token: Mutex<Option<String>>,
    pub events: broadcast::Sender<Event>,
    pub jobs: Jobs,
    /// Cuts and encodes video; ffmpeg unless a test supplies another.
    pub renderer: Arc<dyn Renderer>,
    /// Shared encode core: presets, hardware encoders, the final encode.
    pub encoder: Arc<ytp_encode::Encoder>,
    /// Uploaded media assets with in-memory sidecar cache.
    pub media: crate::media::Service,
    /// Bounded LRU cache for waveform/spectrogram audio slices.
    pub waveforms: WaveformCache,
    /// Runtime-adjustable admin settings.
    pub runtime_settings: RwLock<RuntimeSettings>,
    /// The MIDI library and what YTPMV renders are made from.
    pub ytpmv: crate::ytpmv::Service,
    /// Timeline projects: plans, project renders, previews and their caches.
    pub projects: crate::projects::Service,
    /// Shared cut-clip disk cache used by the renderer and timeline projects.
    pub clip_cache: Option<ClipCache>,
    /// Native pure-Rust Qwen3-TTS synthesis engine.
    pub synth: Arc<ytp_synth::SynthEngine>,
    /// What the chat bots report (empty until `bots::start` runs).
    pub bots: crate::bots::BotRegistry,
}

#[derive(Clone)]
pub struct AppState(Arc<Inner>);

impl Deref for AppState {
    type Target = Inner;

    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl AppState {
    pub async fn new(config: Config) -> Result<Self> {
        let ffmpeg: std::path::PathBuf = config.ffmpeg.clone().unwrap_or_else(|| "ffmpeg".into());
        let clip_cache = (config.clip_cache_mb > 0).then(|| {
            ClipCache::new(
                config.data_dir.join("cache").join("clips"),
                config.clip_cache_mb << 20,
                ffmpeg.clone(),
            )
        });
        let mut renderer = FfmpegRenderer::new(ffmpeg);
        if let Some(cache) = clip_cache.clone() {
            renderer = renderer.with_cache(cache);
        }
        Self::with_renderer_and_cache(config, Arc::new(renderer), clip_cache).await
    }

    pub async fn with_renderer(config: Config, renderer: Arc<dyn Renderer>) -> Result<Self> {
        let ffmpeg = config.ffmpeg.clone().unwrap_or_else(|| "ffmpeg".into());
        let clip_cache = (config.clip_cache_mb > 0).then(|| {
            ClipCache::new(
                config.data_dir.join("cache").join("clips"),
                config.clip_cache_mb << 20,
                ffmpeg,
            )
        });
        Self::with_renderer_and_cache(config, renderer, clip_cache).await
    }

    async fn with_renderer_and_cache(
        config: Config,
        renderer: Arc<dyn Renderer>,
        clip_cache: Option<ClipCache>,
    ) -> Result<Self> {
        std::fs::create_dir_all(&config.data_dir)?;
        let ffmpeg = config.ffmpeg.clone().unwrap_or_else(|| "ffmpeg".into());
        let (presets, preset_problems) =
            ytp_encode::PresetSet::with_dir(&config.data_dir.join("presets"));
        for problem in &preset_problems {
            tracing::warn!(problem = %problem, "a preset file was skipped");
        }
        let encoder = Arc::new(ytp_encode::Encoder::with_presets(ffmpeg.clone(), presets));
        let auth = AuthStore::open(&config.data_dir.join("app.db")).await?;
        let corpora = CorpusStore::open(config.data_dir.join("corpora"), Limits::default())?;
        let setup_token = if auth.user_count().await? == 0 {
            Some(secret::random_secret())
        } else {
            None
        };
        let (events, _) = broadcast::channel(256);
        let jobs = Jobs::new(&config.data_dir, config.job_workers, events.clone());
        let media = crate::media::Service::new(&config.data_dir);
        let projects = crate::projects::Service::new(&config.data_dir, ffmpeg.clone(), encoder.clone(), clip_cache.clone());
        let synth = Arc::new(ytp_synth::SynthEngine::new(config.data_dir.clone(), ffmpeg.clone()));
        let ytpmv = crate::ytpmv::Service::new(&config.data_dir, ffmpeg);
        let runtime_settings = RwLock::new(RuntimeSettings {
            encoder: "auto".to_string(),
            encode_workers: config.job_workers.max(1),
            clip_cache_mb: config.clip_cache_mb,
        });
        let state = Self(Arc::new(Inner {
            config,
            auth,
            corpora,
            limiter: LoginLimiter::default(),
            throttle: Throttle::default(),
            setup_token: Mutex::new(setup_token),
            events,
            jobs,
            renderer,
            encoder,
            media,
            waveforms: WaveformCache::new(64),
            runtime_settings,
            ytpmv,
            projects,
            clip_cache,
            synth,
            bots: crate::bots::BotRegistry::default(),
        }));
        crate::jobs::start_workers(&state);
        Ok(state)
    }

    pub async fn setup_token(&self) -> Option<String> {
        self.setup_token.lock().await.clone()
    }

    /// Publish an event to WebSocket subscribers (no-op if none).
    pub fn publish(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// Evict cached pools, waveform slices, media metadata, and clip cache files.
    pub fn reload_caches(&self) {
        self.jobs.clear_pools();
        self.waveforms.clear();
        self.media.clear_cache();
        self.synth.clear_prompt_cache();
        if let Some(c) = &self.clip_cache {
            c.clear();
        } else {
            let clip_cache = self.config.data_dir.join("cache").join("clips");
            if clip_cache.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&clip_cache) {
                    for entry in rd.flatten() {
                        let p = entry.path();
                        if p.is_file() {
                            let _ = std::fs::remove_file(&p);
                        }
                    }
                }
            }
        }
    }

    /// Sweep expired temp/preview files (>24h) and old job outputs (>7d).
    pub fn sweep_old_files(&self) {
        let now = SystemTime::now();
        let day = Duration::from_secs(24 * 3600);
        let week = Duration::from_secs(7 * 24 * 3600);

        for dir in [
            self.config.data_dir.join("cache").join("previews"),
            self.config.data_dir.join("tmp"),
            self.config.data_dir.join("previews"),
        ] {
            sweep_dir_older_than(&dir, now, day);
        }
        sweep_dir_older_than(&self.config.data_dir.join("output"), now, week);
    }

    /// Housekeeping: expired sessions, stale rate-limit buckets, old outputs/previews.
    pub fn spawn_maintenance(&self) {
        let st = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(600));
            loop {
                tick.tick().await;
                if let Err(e) = st.auth.purge_expired().await {
                    tracing::warn!(error = %e, "session purge failed");
                }
                st.limiter.prune();
                st.throttle.prune();
                let st2 = st.clone();
                let _ = tokio::task::spawn_blocking(move || st2.sweep_old_files()).await;
            }
        });
    }
}

fn sweep_dir_older_than(dir: &Path, now: SystemTime, max_age: Duration) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if now.duration_since(modified).is_ok_and(|age| age > max_age) {
            let _ = std::fs::remove_file(&path);
        }
    }
}
