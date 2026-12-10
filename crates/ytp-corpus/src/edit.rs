//! Corpus editor database operations: browsing sources/clips, editing clips,
//! ratings, boundary reports, settings, tone measurement, noise detection,
//! diagnostics, and splice recipes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use sqlx::sqlite::SqliteConnection;
use sqlx::{Connection, Row};
use ytp_core::{Error, Result};
use ytp_text::userdict::UserDict;

use crate::data::{columns, resolve_in};
use crate::noise::{
    self, decode_s16_as_f32_ffmpeg, FindNoisesReport, NoiseSourceReport,
};
use crate::tone::{
    self, categorise, category_name, compute_statistics, decode_audio_ffmpeg, standardize,
    MeasureToneReport, ToneCategorySummary, ToneClipInput, ToneMeasurement,
};
use crate::{count, open_ro, open_rw, validate_name, CorpusStore, DB_NAME};

pub const BOUNDARY_KINDS: [&str; 4] = ["starts late", "starts early", "ends early", "ends late"];
const DEFAULT_MAX_UNITS: i64 = 8;
const MIN_MAX_UNITS: i64 = 2;
const MAX_MAX_UNITS: i64 = 24;

#[derive(Debug, Clone, Serialize)]
pub struct SourceSummary {
    pub id: i64,
    pub title: Option<String>,
    pub file: String,
    pub clips: i64,
    pub noises: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ClipRating {
    pub word: String,
    pub score: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ClipEntry {
    pub id: i64,
    pub source_id: i64,
    pub word: String,
    pub start_time: f64,
    pub end_time: f64,
    pub source_file: String,
    pub edited: bool,
    pub kind: String,
    #[serde(default)]
    pub ratings: Vec<ClipRating>,
    #[serde(default)]
    pub flags: Vec<String>,
    #[serde(default)]
    pub aligned: bool,
    #[serde(default)]
    pub gap_after: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ClipLocation {
    pub id: i64,
    pub source_id: i64,
    pub word: String,
    pub start_time: f64,
    pub end_time: f64,
    pub source_file: String,
    pub kind: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct NegativeMargin {
    pub id: i64,
    pub source_id: i64,
    pub word: String,
    pub start_time: f64,
    pub end_time: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_start: Option<f64>,
    pub margin: f64,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LowConfidenceClip {
    pub id: i64,
    pub source_id: i64,
    pub word: String,
    pub start_time: f64,
    pub end_time: f64,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DownvotedClip {
    pub clip_id: i64,
    pub source_id: Option<i64>,
    pub clip_word: Option<String>,
    pub target_word: String,
    pub score: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Diagnostics {
    pub clips: i64,
    pub words: i64,
    pub noises: i64,
    pub sources: i64,
    pub edited: i64,
    pub recipes: i64,
    pub boundary_reports: i64,
    pub missing_files: Vec<String>,
    pub invalid_clips: i64,
    pub out_of_range: i64,
    #[serde(default)]
    pub unindexed_downloads: Vec<String>,
    #[serde(default)]
    pub negative_margins: Vec<NegativeMargin>,
    #[serde(default)]
    pub low_confidence_clips: Vec<LowConfidenceClip>,
    #[serde(default)]
    pub words_missing_pronunciations: Vec<String>,
    #[serde(default)]
    pub downvoted_clips: Vec<DownvotedClip>,
    #[serde(default)]
    pub aligned_clips: i64,
    #[serde(default)]
    pub alignment_coverage: f64,
    #[serde(default)]
    pub corpus_gop: i64,
    #[serde(default)]
    pub schema_version: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecipeEntry {
    pub word: String,
    pub groups: Value,
}

#[inline]
fn round4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

#[inline]
fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// Validate a clip or recipe word: trimmed, non-empty, printable, at most 200 chars.
pub fn validate_word(word: &str) -> Result<String> {
    let w = word.trim();
    if w.is_empty() {
        return Err(Error::invalid("word must not be empty"));
    }
    if w.chars().count() > 200 {
        return Err(Error::invalid("word must be at most 200 characters"));
    }
    if w.chars().any(char::is_control) {
        return Err(Error::invalid("word must contain only printable characters"));
    }
    Ok(w.to_string())
}

fn validate_key(key: &str) -> Result<String> {
    let k = key.trim();
    if k.is_empty() {
        return Err(Error::invalid("setting key must not be empty"));
    }
    if k.chars().count() > 128 || k.chars().any(char::is_control) {
        return Err(Error::invalid("invalid setting key"));
    }
    Ok(k.to_string())
}

fn validate_span(start_time: f64, end_time: f64) -> Result<()> {
    if !start_time.is_finite() || !end_time.is_finite() {
        return Err(Error::invalid("start_time and end_time must be finite"));
    }
    if start_time < 0.0 || start_time >= end_time {
        return Err(Error::invalid("must have 0.0 <= start_time < end_time"));
    }
    Ok(())
}

fn clip_table(kind: &str) -> Result<&'static str> {
    match kind {
        "word" => Ok("word_clips"),
        "noise" => Ok("noise_clips"),
        _ => Err(Error::invalid("kind must be 'word' or 'noise'")),
    }
}

fn like_pattern(q: Option<&str>) -> Option<String> {
    let q = q.map(str::trim).filter(|s| !s.is_empty())?;
    let mut esc = String::with_capacity(q.len() + 2);
    esc.push('%');
    for c in q.chars() {
        if matches!(c, '%' | '_' | '\\') {
            esc.push('\\');
        }
        esc.push(c);
    }
    esc.push('%');
    Some(esc)
}

async fn table_exists(conn: &mut SqliteConnection, table: &str) -> Result<bool> {
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
    )
    .bind(table)
    .fetch_one(&mut *conn)
    .await?;
    Ok(n > 0)
}

async fn has_column(conn: &mut SqliteConnection, table: &str, col: &str) -> bool {
    columns(conn, table).await.iter().any(|c| c == col)
}

async fn ensure_noise_table(conn: &mut SqliteConnection) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS noise_clips (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            source_id INTEGER NOT NULL,
            word TEXT NOT NULL,
            start_time REAL NOT NULL,
            end_time REAL NOT NULL,
            source_file TEXT NOT NULL
        )",
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn ensure_recipes_table(conn: &mut SqliteConnection) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS splice_recipes (
            word TEXT PRIMARY KEY,
            recipe TEXT NOT NULL
        )",
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn ensure_ratings_table(conn: &mut SqliteConnection) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS splice_ratings (
            word TEXT NOT NULL,
            clip_id INTEGER NOT NULL,
            score INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (word, clip_id)
        )",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS idx_sr_clip ON splice_ratings(clip_id)")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn ensure_boundary_table(conn: &mut SqliteConnection) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS boundary_reports (
            clip_id INTEGER NOT NULL,
            kind TEXT NOT NULL,
            count INTEGER NOT NULL DEFAULT 1,
            PRIMARY KEY (clip_id, kind)
        )",
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn ensure_settings_table(conn: &mut SqliteConnection) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        )",
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn ensure_tone_tables(conn: &mut SqliteConnection) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS clip_tone (
            clip_id INTEGER PRIMARY KEY,
            pitch REAL,
            pitch_start REAL,
            pitch_end REAL,
            movement REAL,
            loudness REAL,
            pace REAL,
            brightness REAL,
            category INTEGER
        )",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS tone_categories (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            centroid TEXT NOT NULL,
            size INTEGER NOT NULL
        )",
    )
    .execute(&mut *conn)
    .await?;
    ensure_settings_table(conn).await?;
    Ok(())
}

/// Check if stored JSON phoneme timings fell outside the clip duration (`phone_align::outside`).
fn phones_outside(raw: Option<&str>, duration: f64) -> bool {
    const TOL: f64 = 0.06;
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Ok(items) = serde_json::from_str::<Vec<(String, f64, f64)>>(raw) else {
        return true;
    };
    if items.is_empty() {
        return false;
    }
    let mut first = f64::INFINITY;
    let mut last = f64::NEG_INFINITY;
    for (_, a, b) in items {
        if !a.is_finite() || !b.is_finite() {
            return true;
        }
        if a < first {
            first = a;
        }
        if b > last {
            last = b;
        }
    }
    first < -TOL || last > duration + TOL
}

/// Shift stored JSON phoneme timings by `delta` seconds (`phone_align::shift_stored`).
fn shift_stored_phones(raw: Option<&str>, delta: f64) -> Option<String> {
    let raw = raw.map(str::trim).filter(|s| !s.is_empty())?;
    let items: Vec<(String, f64, f64)> = serde_json::from_str(raw).ok()?;
    let shifted: Vec<(String, f64, f64)> = items
        .into_iter()
        .map(|(p, a, b)| (p, round4(a + delta), round4(b + delta)))
        .collect();
    serde_json::to_string(&shifted).ok()
}

fn load_corpus_userdict(root: &Path, dir: &Path) -> Option<Arc<UserDict>> {
    let shared = root
        .parent()
        .and_then(|p| std::fs::read_to_string(p.join("pronunciations.csv")).ok());
    let local = std::fs::read_to_string(dir.join("pronunciations.csv")).ok();
    if shared.is_none() && local.is_none() {
        None
    } else {
        Some(Arc::new(UserDict::from_csv(
            shared.as_deref(),
            local.as_deref(),
        )))
    }
}

fn words_known_flags(words: &[&str], dict: Option<&Arc<UserDict>>) -> HashMap<String, bool> {
    let _guard = ytp_text::userdict::scope(dict);
    let mut out = HashMap::with_capacity(words.len());
    for &w in words {
        if !out.contains_key(w) {
            out.insert(w.to_string(), ytp_text::word_to_phonemes(w).is_some());
        }
    }
    out
}

fn find_missing_pronunciations(words: &[String], dict: Option<&Arc<UserDict>>) -> Vec<String> {
    let _guard = ytp_text::userdict::scope(dict);
    words
        .iter()
        .filter(|w| ytp_text::word_to_phonemes(w).is_none())
        .cloned()
        .collect()
}

async fn lookup_source_rel(conn: &mut SqliteConnection, source_id: i64) -> Result<Option<String>> {
    let from_sources: Option<String> =
        sqlx::query_scalar("SELECT source_file FROM sources WHERE id = ? LIMIT 1")
            .bind(source_id)
            .fetch_optional(&mut *conn)
            .await?;
    if from_sources.is_some() {
        return Ok(from_sources);
    }
    let from_clips: Option<String> =
        sqlx::query_scalar("SELECT source_file FROM word_clips WHERE source_id = ? LIMIT 1")
            .bind(source_id)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(from_clips)
}

/// The source's recorded duration in seconds, when the corpus has that column
/// and a positive value for it.
async fn source_duration(conn: &mut SqliteConnection, source_id: i64) -> Result<Option<f64>> {
    if !has_column(conn, "sources", "duration").await {
        return Ok(None);
    }
    let duration: Option<f64> =
        sqlx::query_scalar::<_, Option<f64>>("SELECT duration FROM sources WHERE id = ? LIMIT 1")
            .bind(source_id)
            .fetch_optional(&mut *conn)
            .await?
            .flatten();
    Ok(duration.filter(|d| d.is_finite() && *d > 0.0))
}

/// The duration of the source that clip `id` in `table` belongs to.
async fn clip_source_duration(
    conn: &mut SqliteConnection,
    table: &str,
    id: i64,
) -> Result<Option<f64>> {
    if !has_column(conn, "sources", "duration").await {
        return Ok(None);
    }
    let sql = format!(
        "SELECT s.duration FROM {table} c JOIN sources s ON s.id = c.source_id WHERE c.id = ? LIMIT 1"
    );
    let duration: Option<f64> = sqlx::query_scalar::<_, Option<f64>>(&sql)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .flatten();
    Ok(duration.filter(|d| d.is_finite() && *d > 0.0))
}

/// Reject a span that lies past a known source duration. No column or a
/// non-positive duration means the corpus predates the check: accept.
fn check_span_in_source(start_time: f64, end_time: f64, duration: f64) -> Result<()> {
    if end_time > duration + 1e-6 || start_time >= duration {
        return Err(Error::invalid(format!(
            "must have 0.0 <= start_time < end_time <= source duration ({duration} s)"
        )));
    }
    Ok(())
}

struct RawClipRow {
    id: i64,
    source_id: i64,
    word: String,
    start_time: f64,
    end_time: f64,
    source_file: String,
    edited: bool,
    aligned: bool,
    kind: String,
    phones: Option<String>,
}

async fn enrich_raw_clips(
    conn: &mut SqliteConnection,
    raws: Vec<RawClipRow>,
    dict: Option<&Arc<UserDict>>,
) -> Result<Vec<ClipEntry>> {
    if raws.is_empty() {
        return Ok(Vec::new());
    }

    let word_clip_ids: BTreeSet<i64> = raws
        .iter()
        .filter(|r| r.kind == "word")
        .map(|r| r.id)
        .collect();
    let source_ids: BTreeSet<i64> = raws.iter().map(|r| r.source_id).collect();

    let mut ratings_map: HashMap<i64, Vec<ClipRating>> = HashMap::new();
    if !word_clip_ids.is_empty() && table_exists(conn, "splice_ratings").await? {
        let placeholders = vec!["?"; word_clip_ids.len()].join(",");
        let sql = format!(
            "SELECT clip_id, word, score FROM splice_ratings WHERE clip_id IN ({placeholders}) ORDER BY clip_id, word"
        );
        let mut q = sqlx::query(&sql);
        for &cid in &word_clip_ids {
            q = q.bind(cid);
        }
        for r in q.fetch_all(&mut *conn).await? {
            let cid: i64 = r.get(0);
            ratings_map.entry(cid).or_default().push(ClipRating {
                word: r.get(1),
                score: r.get(2),
            });
        }
    }

    let mut reports_map: HashMap<i64, Vec<String>> = HashMap::new();
    if !word_clip_ids.is_empty() && table_exists(conn, "boundary_reports").await? {
        let br_cols = columns(conn, "boundary_reports").await;
        let has_kind = br_cols.iter().any(|c| c == "kind");
        let placeholders = vec!["?"; word_clip_ids.len()].join(",");
        if has_kind {
            let sql = format!(
                "SELECT clip_id, kind, count FROM boundary_reports WHERE clip_id IN ({placeholders}) ORDER BY clip_id, kind"
            );
            let mut q = sqlx::query(&sql);
            for &cid in &word_clip_ids {
                q = q.bind(cid);
            }
            for r in q.fetch_all(&mut *conn).await? {
                let cid: i64 = r.get(0);
                let bkind: String = r.get(1);
                let count: i64 = r.get(2);
                let label = if count > 1 {
                    format!("reported: {bkind} ×{count}")
                } else {
                    format!("reported: {bkind}")
                };
                reports_map.entry(cid).or_default().push(label);
            }
        } else {
            let sql = format!(
                "SELECT clip_id, count FROM boundary_reports WHERE clip_id IN ({placeholders})"
            );
            let mut q = sqlx::query(&sql);
            for &cid in &word_clip_ids {
                q = q.bind(cid);
            }
            for r in q.fetch_all(&mut *conn).await? {
                let cid: i64 = r.get(0);
                let count: i64 = r.get(1);
                let label = if count > 1 {
                    format!("reported ×{count}")
                } else {
                    "reported".to_string()
                };
                reports_map.entry(cid).or_default().push(label);
            }
        }
    }

    let mut starts_by_source: HashMap<i64, Vec<f64>> = HashMap::with_capacity(source_ids.len());
    if !source_ids.is_empty() {
        let placeholders = vec!["?"; source_ids.len()].join(",");
        let sql = format!(
            "SELECT source_id, start_time FROM word_clips WHERE source_id IN ({placeholders}) ORDER BY source_id, start_time"
        );
        let mut q = sqlx::query(&sql);
        for &sid in &source_ids {
            q = q.bind(sid);
        }
        for r in q.fetch_all(&mut *conn).await? {
            starts_by_source
                .entry(r.get(0))
                .or_default()
                .push(r.get(1));
        }
    }

    let corpus_aligned = if has_column(conn, "word_clips", "phones").await {
        sqlx::query_scalar::<_, i64>(
            "SELECT EXISTS(SELECT 1 FROM word_clips WHERE phones IS NOT NULL AND phones != '' LIMIT 1)",
        )
        .fetch_one(&mut *conn)
        .await?
            != 0
    } else {
        false
    };

    let unaligned_words: Vec<&str> = if corpus_aligned {
        raws.iter()
            .filter(|r| r.kind == "word" && !r.aligned)
            .map(|r| r.word.as_str())
            .collect()
    } else {
        Vec::new()
    };
    let known = if unaligned_words.is_empty() {
        HashMap::new()
    } else {
        words_known_flags(&unaligned_words, dict)
    };

    let mut out = Vec::with_capacity(raws.len());
    for r in raws {
        let dur = r.end_time - r.start_time;
        let gap_after = starts_by_source.get(&r.source_id).and_then(|starts| {
            let j = starts.partition_point(|&s| s <= r.start_time);
            starts.get(j).map(|&nxt| round4(nxt - r.end_time))
        });
        let ratings = if r.kind == "word" {
            ratings_map.remove(&r.id).unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut flags = Vec::new();
        if dur < 0.06 {
            flags.push("very short".to_string());
        }
        if gap_after.is_some_and(|g| g < 0.0) {
            flags.push("overlaps next".to_string());
        }
        if dur > 1.5 {
            flags.push("very long".to_string());
        }
        if ratings.iter().any(|rt| rt.score < 0) {
            flags.push("downvoted".to_string());
        }
        if r.kind == "word" {
            if corpus_aligned && !r.aligned {
                if known.get(&r.word).copied().unwrap_or(false) {
                    flags.push("not aligned".to_string());
                } else {
                    flags.push("no pronunciation".to_string());
                }
            } else if phones_outside(r.phones.as_deref(), dur) {
                flags.push("alignment moved off".to_string());
            }
            if let Some(reps) = reports_map.get(&r.id) {
                flags.extend(reps.iter().cloned());
            }
        }

        out.push(ClipEntry {
            id: r.id,
            source_id: r.source_id,
            word: r.word,
            start_time: r.start_time,
            end_time: r.end_time,
            source_file: r.source_file,
            edited: r.edited,
            kind: r.kind,
            ratings,
            flags,
            aligned: r.aligned,
            gap_after,
        });
    }
    Ok(out)
}

async fn fetch_clip(
    conn: &mut SqliteConnection,
    table: &str,
    kind: &str,
    edited_col: bool,
    phones_col: bool,
    id: i64,
    dict: Option<&Arc<UserDict>>,
) -> Result<Option<ClipEntry>> {
    let aligned_expr = if kind == "noise" {
        "1"
    } else if phones_col {
        "(phones IS NOT NULL AND phones != '')"
    } else {
        "0"
    };
    let phones_expr = if kind == "word" && phones_col {
        "phones"
    } else {
        "NULL"
    };
    let sql = format!(
        "SELECT id, source_id, word, start_time, end_time, source_file, {}, {aligned_expr}, {phones_expr} FROM {table} WHERE id = ?",
        if edited_col { "COALESCE(edited, 0)" } else { "0" },
    );
    let Some(r) = sqlx::query(&sql).bind(id).fetch_optional(&mut *conn).await? else {
        return Ok(None);
    };
    let raw = RawClipRow {
        id: r.get(0),
        source_id: r.get(1),
        word: r.get(2),
        start_time: r.get(3),
        end_time: r.get(4),
        source_file: r.get(5),
        edited: r.get::<i64, _>(6) != 0,
        aligned: r.get::<i64, _>(7) != 0,
        kind: kind.to_string(),
        phones: r.get(8),
    };
    let mut entries = enrich_raw_clips(conn, vec![raw], dict).await?;
    Ok(entries.pop())
}

impl CorpusStore {
    fn corpus_paths(&self, name: &str) -> Result<(PathBuf, PathBuf)> {
        validate_name(name).map_err(|_| Error::not_found("no such corpus"))?;
        let dir = self.dir(name);
        let db = dir.join(DB_NAME);
        if !db.is_file() {
            return Err(Error::not_found("no such corpus"));
        }
        Ok((dir, db))
    }

    /// Every source in the corpus with its word and noise clip counts.
    pub async fn sources(&self, name: &str) -> Result<Vec<SourceSummary>> {
        let (_, db) = self.corpus_paths(name)?;
        let mut conn = open_ro(&db).await?;
        let res = async {
            let rows = sqlx::query("SELECT id, title, source_file FROM sources ORDER BY id")
                .fetch_all(&mut conn)
                .await?;
            let clip_counts: HashMap<i64, i64> = sqlx::query_as(
                "SELECT source_id, count(*) FROM word_clips GROUP BY source_id",
            )
            .fetch_all(&mut conn)
            .await?
            .into_iter()
            .collect();
            let noise_counts: HashMap<i64, i64> = if table_exists(&mut conn, "noise_clips").await? {
                sqlx::query_as("SELECT source_id, count(*) FROM noise_clips GROUP BY source_id")
                    .fetch_all(&mut conn)
                    .await?
                    .into_iter()
                    .collect()
            } else {
                HashMap::new()
            };
            Ok::<_, Error>(
                rows.into_iter()
                    .map(|r| {
                        let id: i64 = r.get(0);
                        SourceSummary {
                            id,
                            title: r.get(1),
                            file: r.get(2),
                            clips: clip_counts.get(&id).copied().unwrap_or(0),
                            noises: noise_counts.get(&id).copied().unwrap_or(0),
                        }
                    })
                    .collect(),
            )
        }
        .await;
        let _ = conn.close().await;
        res
    }

    /// Paginated, filterable clips (`kind` is `"word"`, `"noise"`, or `"all"`).
    pub async fn clips(
        &self,
        name: &str,
        source_id: Option<i64>,
        q: Option<&str>,
        kind: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ClipEntry>> {
        if !matches!(kind, "word" | "noise" | "all") {
            return Err(Error::invalid("kind must be 'word', 'noise', or 'all'"));
        }
        let (dir, db) = self.corpus_paths(name)?;
        let dict = load_corpus_userdict(self.root(), &dir);
        let limit = limit.min(2000) as i64;
        let offset = offset as i64;
        let pattern = like_pattern(q);
        let mut conn = open_ro(&db).await?;
        let res = async {
            let has_noises = table_exists(&mut conn, "noise_clips").await?;
            if kind == "noise" && !has_noises {
                return Ok(Vec::new());
            }
            let wc_cols = columns(&mut conn, "word_clips").await;
            let wc_edited = if wc_cols.iter().any(|c| c == "edited") {
                "COALESCE(edited, 0)"
            } else {
                "0"
            };
            let wc_has_phones = wc_cols.iter().any(|c| c == "phones");
            let wc_aligned = if wc_has_phones {
                "(phones IS NOT NULL AND phones != '')"
            } else {
                "0"
            };
            let wc_phones = if wc_has_phones { "phones" } else { "NULL" };
            let nc_edited = if has_noises && has_column(&mut conn, "noise_clips", "edited").await {
                "COALESCE(edited, 0)"
            } else {
                "0"
            };
            let sql = match (kind, has_noises) {
                ("word", _) | ("all", false) => format!(
                    "SELECT id, source_id, word, start_time, end_time, source_file, {wc_edited} AS edited, {wc_aligned} AS aligned, 'word' AS kind, {wc_phones} AS phones
                     FROM word_clips
                     WHERE (?1 IS NULL OR source_id = ?1)
                       AND (?2 IS NULL OR word LIKE ?2 ESCAPE '\\')
                     ORDER BY source_id, start_time, id
                     LIMIT ?3 OFFSET ?4"
                ),
                ("noise", true) => format!(
                    "SELECT id, source_id, word, start_time, end_time, source_file, {nc_edited} AS edited, 1 AS aligned, 'noise' AS kind, NULL AS phones
                     FROM noise_clips
                     WHERE (?1 IS NULL OR source_id = ?1)
                       AND (?2 IS NULL OR word LIKE ?2 ESCAPE '\\')
                     ORDER BY source_id, start_time, id
                     LIMIT ?3 OFFSET ?4"
                ),
                ("all", true) => format!(
                    "SELECT id, source_id, word, start_time, end_time, source_file, edited, aligned, kind, phones FROM (
                        SELECT id, source_id, word, start_time, end_time, source_file, {wc_edited} AS edited, {wc_aligned} AS aligned, 'word' AS kind, {wc_phones} AS phones
                        FROM word_clips
                        WHERE (?1 IS NULL OR source_id = ?1)
                          AND (?2 IS NULL OR word LIKE ?2 ESCAPE '\\')
                        UNION ALL
                        SELECT id, source_id, word, start_time, end_time, source_file, {nc_edited} AS edited, 1 AS aligned, 'noise' AS kind, NULL AS phones
                        FROM noise_clips
                        WHERE (?1 IS NULL OR source_id = ?1)
                          AND (?2 IS NULL OR word LIKE ?2 ESCAPE '\\')
                    )
                    ORDER BY source_id, start_time, id
                    LIMIT ?3 OFFSET ?4"
                ),
                _ => unreachable!(),
            };
            let rows = sqlx::query(&sql)
                .bind(source_id)
                .bind(pattern.as_deref())
                .bind(limit)
                .bind(offset)
                .fetch_all(&mut conn)
                .await?;
            let raws: Vec<RawClipRow> = rows
                .into_iter()
                .map(|r| RawClipRow {
                    id: r.get(0),
                    source_id: r.get(1),
                    word: r.get(2),
                    start_time: r.get(3),
                    end_time: r.get(4),
                    source_file: r.get(5),
                    edited: r.get::<i64, _>(6) != 0,
                    aligned: r.get::<i64, _>(7) != 0,
                    kind: r.get(8),
                    phones: r.get(9),
                })
                .collect();
            enrich_raw_clips(&mut conn, raws, dict.as_ref()).await
        }
        .await;
        let _ = conn.close().await;
        res
    }

    /// Resolve a source's file path strictly inside the corpus directory.
    pub async fn source_file(&self, name: &str, source_id: i64) -> Result<PathBuf> {
        let (dir, db) = self.corpus_paths(name)?;
        let mut conn = open_ro(&db).await?;
        let rel = lookup_source_rel(&mut conn, source_id).await;
        let _ = conn.close().await;
        let rel = rel?.ok_or_else(|| Error::not_found("no such source"))?;
        let path = resolve_in(&dir, &rel).ok_or_else(|| Error::not_found("source file not found"))?;
        if !path.is_file() {
            return Err(Error::not_found("source file not found"));
        }
        Ok(path)
    }

    /// Look up which source and time span `clip_id` belongs to across word and noise clips.
    pub async fn locate_clip(&self, name: &str, clip_id: i64) -> Result<Option<ClipLocation>> {
        let (_, db) = self.corpus_paths(name)?;
        let mut conn = open_ro(&db).await?;
        let res = async {
            let has_noises = table_exists(&mut conn, "noise_clips").await?;
            for (kind, table) in [("word", "word_clips"), ("noise", "noise_clips")] {
                if kind == "noise" && !has_noises {
                    continue;
                }
                let sql = format!(
                    "SELECT id, source_id, word, start_time, end_time, source_file FROM {table} WHERE id = ? LIMIT 1"
                );
                if let Some(r) = sqlx::query(&sql).bind(clip_id).fetch_optional(&mut conn).await? {
                    return Ok::<_, Error>(Some(ClipLocation {
                        id: r.get(0),
                        source_id: r.get(1),
                        word: r.get(2),
                        start_time: r.get(3),
                        end_time: r.get(4),
                        source_file: r.get(5),
                        kind: kind.to_string(),
                    }));
                }
            }
            Ok(None)
        }
        .await;
        let _ = conn.close().await;
        res
    }

    /// Resolve each clip id's source file path strictly inside the corpus directory.
    pub async fn clip_source_files(
        &self,
        name: &str,
        clip_ids: &[i64],
    ) -> Result<HashMap<i64, PathBuf>> {
        let (dir, db) = self.corpus_paths(name)?;
        let mut conn = open_ro(&db).await?;
        let res = async {
            let has_noises = table_exists(&mut conn, "noise_clips").await?;
            let mut out = HashMap::new();
            for &id in clip_ids {
                if out.contains_key(&id) {
                    continue;
                }
                let mut rel: Option<String> =
                    sqlx::query_scalar("SELECT source_file FROM word_clips WHERE id = ? LIMIT 1")
                        .bind(id)
                        .fetch_optional(&mut conn)
                        .await?;
                if rel.is_none() && has_noises {
                    rel = sqlx::query_scalar(
                        "SELECT source_file FROM noise_clips WHERE id = ? LIMIT 1",
                    )
                    .bind(id)
                    .fetch_optional(&mut conn)
                    .await?;
                }
                let rel = rel.ok_or_else(|| Error::not_found(format!("no such clip {id}")))?;
                let path = resolve_in(&dir, &rel)
                    .ok_or_else(|| Error::not_found("source file not found"))?;
                if !path.is_file() {
                    return Err(Error::not_found("source file not found"));
                }
                out.insert(id, path);
            }
            Ok::<_, Error>(out)
        }
        .await;
        let _ = conn.close().await;
        res
    }

    /// Update an existing clip's word and time span.
    pub async fn update_clip(
        &self,
        name: &str,
        id: i64,
        kind: &str,
        word: &str,
        start_time: f64,
        end_time: f64,
    ) -> Result<ClipEntry> {
        let table = clip_table(kind)?;
        let word = validate_word(word)?;
        validate_span(start_time, end_time)?;
        let (dir, db) = self.corpus_paths(name)?;
        let dict = load_corpus_userdict(self.root(), &dir);
        let _guard = self.write_lock.lock().await;
        let mut conn = open_rw(&db).await?;
        let res = async {
            if kind == "noise" {
                ensure_noise_table(&mut conn).await?;
            }
            let cols = columns(&mut conn, table).await;
            let edited_col = cols.iter().any(|c| c == "edited");
            let phones_col = kind == "word" && cols.iter().any(|c| c == "phones");

            let old_row = {
                let phones_sel = if phones_col { "phones" } else { "NULL" };
                let sql = format!("SELECT word, start_time, {phones_sel} FROM {table} WHERE id = ?");
                sqlx::query(&sql)
                    .bind(id)
                    .fetch_optional(&mut conn)
                    .await?
                    .ok_or_else(|| Error::not_found("no such clip"))?
            };
            let old_word: String = old_row.get(0);
            let old_start: f64 = old_row.get(1);
            let old_phones: Option<String> = old_row.get(2);

            if let Some(duration) = clip_source_duration(&mut conn, table, id).await? {
                check_span_in_source(start_time, end_time, duration)?;
            }

            let sql = if edited_col {
                format!(
                    "UPDATE {table} SET word = ?, start_time = ?, end_time = ?, edited = 1 WHERE id = ?"
                )
            } else {
                format!("UPDATE {table} SET word = ?, start_time = ?, end_time = ? WHERE id = ?")
            };
            sqlx::query(&sql)
                .bind(&word)
                .bind(start_time)
                .bind(end_time)
                .bind(id)
                .execute(&mut conn)
                .await?;

            if kind == "word" {
                for cache_table in ["clip_alignments", "clip_cache", "clip_tone"] {
                    if table_exists(&mut conn, cache_table).await? {
                        let del = format!("DELETE FROM {cache_table} WHERE clip_id = ?");
                        sqlx::query(&del).bind(id).execute(&mut conn).await?;
                    }
                }
                if phones_col && old_phones.as_deref().is_some_and(|s| !s.is_empty()) {
                    let next_phones = if word != old_word {
                        None
                    } else {
                        let shift = old_start - start_time;
                        let candidate = if shift.abs() > 1e-9 {
                            shift_stored_phones(old_phones.as_deref(), shift)
                        } else {
                            old_phones
                        };
                        if phones_outside(candidate.as_deref(), end_time - start_time) {
                            None
                        } else {
                            candidate
                        }
                    };
                    sqlx::query("UPDATE word_clips SET phones = ? WHERE id = ?")
                        .bind(next_phones)
                        .bind(id)
                        .execute(&mut conn)
                        .await?;
                }
            }

            fetch_clip(
                &mut conn,
                table,
                kind,
                edited_col,
                phones_col,
                id,
                dict.as_ref(),
            )
            .await?
            .ok_or_else(|| Error::not_found("no such clip"))
        }
        .await;
        let _ = conn.close().await;
        if res.is_ok() {
            self.invalidate(name);
        }
        res
    }

    /// Add a new clip to `word_clips` or `noise_clips` for an existing `source_id`.
    pub async fn add_clip(
        &self,
        name: &str,
        source_id: i64,
        kind: &str,
        word: &str,
        start_time: f64,
        end_time: f64,
    ) -> Result<ClipEntry> {
        let table = clip_table(kind)?;
        let word = validate_word(word)?;
        validate_span(start_time, end_time)?;
        let (dir, db) = self.corpus_paths(name)?;
        let dict = load_corpus_userdict(self.root(), &dir);
        let _guard = self.write_lock.lock().await;
        let mut conn = open_rw(&db).await?;
        let res = async {
            if kind == "noise" {
                ensure_noise_table(&mut conn).await?;
            }
            let source_file = lookup_source_rel(&mut conn, source_id)
                .await?
                .ok_or_else(|| Error::not_found("no such source"))?;
            if let Some(duration) = source_duration(&mut conn, source_id).await? {
                check_span_in_source(start_time, end_time, duration)?;
            }
            let cols = columns(&mut conn, table).await;
            let edited_col = cols.iter().any(|c| c == "edited");
            let phones_col = kind == "word" && cols.iter().any(|c| c == "phones");
            let sql = if edited_col {
                format!(
                    "INSERT INTO {table} (source_id, word, start_time, end_time, source_file, edited)
                     VALUES (?, ?, ?, ?, ?, 1)"
                )
            } else {
                format!(
                    "INSERT INTO {table} (source_id, word, start_time, end_time, source_file)
                     VALUES (?, ?, ?, ?, ?)"
                )
            };
            let done = sqlx::query(&sql)
                .bind(source_id)
                .bind(&word)
                .bind(start_time)
                .bind(end_time)
                .bind(&source_file)
                .execute(&mut conn)
                .await?;
            let id = done.last_insert_rowid();
            fetch_clip(
                &mut conn,
                table,
                kind,
                edited_col,
                phones_col,
                id,
                dict.as_ref(),
            )
            .await?
            .ok_or_else(|| Error::not_found("no such clip"))
        }
        .await;
        let _ = conn.close().await;
        if res.is_ok() {
            self.invalidate(name);
        }
        res
    }

    /// Delete a clip from `word_clips` or `noise_clips`.
    pub async fn delete_clip(&self, name: &str, id: i64, kind: &str) -> Result<()> {
        let table = clip_table(kind)?;
        let (_, db) = self.corpus_paths(name)?;
        let _guard = self.write_lock.lock().await;
        let mut conn = open_rw(&db).await?;
        let res = async {
            if kind == "noise" {
                ensure_noise_table(&mut conn).await?;
            }
            let sql = format!("DELETE FROM {table} WHERE id = ?");
            let done = sqlx::query(&sql).bind(id).execute(&mut conn).await?;
            if done.rows_affected() == 0 {
                return Err(Error::not_found("no such clip"));
            }
            if kind == "word" {
                for dep in [
                    "splice_ratings",
                    "boundary_reports",
                    "clip_alignments",
                    "clip_cache",
                    "clip_tone",
                ] {
                    if table_exists(&mut conn, dep).await? {
                        let del = format!("DELETE FROM {dep} WHERE clip_id = ?");
                        sqlx::query(&del).bind(id).execute(&mut conn).await?;
                    }
                }
            }
            Ok::<_, Error>(())
        }
        .await;
        let _ = conn.close().await;
        if res.is_ok() {
            self.invalidate(name);
        }
        res
    }

    /// Set a word clip's rating score for target `word` (`score == 0` deletes the rating).
    pub async fn set_clip_rating(
        &self,
        name: &str,
        word: &str,
        clip_id: i64,
        score: i64,
    ) -> Result<Vec<ClipRating>> {
        let word = validate_word(word)?.to_lowercase();
        let (_, db) = self.corpus_paths(name)?;
        let _guard = self.write_lock.lock().await;
        let mut conn = open_rw(&db).await?;
        let res = async {
            let exists: Option<i64> =
                sqlx::query_scalar("SELECT 1 FROM word_clips WHERE id = ? LIMIT 1")
                    .bind(clip_id)
                    .fetch_optional(&mut conn)
                    .await?;
            if exists.is_none() {
                return Err(Error::not_found(format!("no word clip {clip_id}")));
            }
            ensure_ratings_table(&mut conn).await?;
            if score == 0 {
                sqlx::query("DELETE FROM splice_ratings WHERE word = ? AND clip_id = ?")
                    .bind(&word)
                    .bind(clip_id)
                    .execute(&mut conn)
                    .await?;
            } else {
                sqlx::query(
                    "INSERT INTO splice_ratings (word, clip_id, score) VALUES (?, ?, ?)
                     ON CONFLICT(word, clip_id) DO UPDATE SET score = excluded.score",
                )
                .bind(&word)
                .bind(clip_id)
                .bind(score)
                .execute(&mut conn)
                .await?;
            }
            let rows: Vec<(String, i64)> = sqlx::query_as(
                "SELECT word, score FROM splice_ratings WHERE clip_id = ? ORDER BY word",
            )
            .bind(clip_id)
            .fetch_all(&mut conn)
            .await?;
            Ok::<_, Error>(
                rows.into_iter()
                    .map(|(word, score)| ClipRating { word, score })
                    .collect(),
            )
        }
        .await;
        let _ = conn.close().await;
        if res.is_ok() {
            self.invalidate(name);
        }
        res
    }

    /// Record a boundary fault report for word clip `clip_id`; returns total report count.
    pub async fn add_boundary_report(
        &self,
        name: &str,
        clip_id: i64,
        fault: &str,
        word: Option<&str>,
    ) -> Result<i64> {
        let fault = fault.trim();
        if !BOUNDARY_KINDS.contains(&fault) {
            return Err(Error::invalid(format!(
                "fault must be one of {}",
                BOUNDARY_KINDS.join(", ")
            )));
        }
        if let Some(w) = word {
            if !w.trim().is_empty() {
                validate_word(w)?;
            }
        }
        let (_, db) = self.corpus_paths(name)?;
        let _guard = self.write_lock.lock().await;
        let mut conn = open_rw(&db).await?;
        let res = async {
            let exists: Option<i64> =
                sqlx::query_scalar("SELECT 1 FROM word_clips WHERE id = ? LIMIT 1")
                    .bind(clip_id)
                    .fetch_optional(&mut conn)
                    .await?;
            if exists.is_none() {
                return Err(Error::not_found(format!("no word clip {clip_id}")));
            }
            ensure_boundary_table(&mut conn).await?;
            if has_column(&mut conn, "boundary_reports", "kind").await {
                sqlx::query(
                    "INSERT INTO boundary_reports (clip_id, kind, count) VALUES (?, ?, 1)
                     ON CONFLICT(clip_id, kind) DO UPDATE SET count = count + 1",
                )
                .bind(clip_id)
                .bind(fault)
                .execute(&mut conn)
                .await?;
            } else {
                let done = sqlx::query(
                    "UPDATE boundary_reports SET count = count + 1 WHERE clip_id = ?",
                )
                .bind(clip_id)
                .execute(&mut conn)
                .await?;
                if done.rows_affected() == 0 {
                    sqlx::query("INSERT INTO boundary_reports (clip_id, count) VALUES (?, 1)")
                        .bind(clip_id)
                        .execute(&mut conn)
                        .await?;
                }
            }
            let total: i64 = sqlx::query_scalar(
                "SELECT COALESCE(SUM(count), 0) FROM boundary_reports WHERE clip_id = ?",
            )
            .bind(clip_id)
            .fetch_one(&mut conn)
            .await?;
            Ok::<_, Error>(total)
        }
        .await;
        let _ = conn.close().await;
        if res.is_ok() {
            self.invalidate(name);
        }
        res
    }

    /// Read a per-corpus setting from `settings` (`None` if unset or table absent).
    pub async fn get_setting(&self, name: &str, key: &str) -> Result<Option<String>> {
        let key = validate_key(key)?;
        let (_, db) = self.corpus_paths(name)?;
        let mut conn = open_ro(&db).await?;
        let res = async {
            if !table_exists(&mut conn, "settings").await? {
                return Ok(None);
            }
            let val: Option<String> =
                sqlx::query_scalar("SELECT value FROM settings WHERE key = ? LIMIT 1")
                    .bind(&key)
                    .fetch_optional(&mut conn)
                    .await?;
            Ok::<_, Error>(val)
        }
        .await;
        let _ = conn.close().await;
        res
    }

    /// Persist a per-corpus setting in `settings`, validating `splice_mode` and `max_units`.
    pub async fn set_setting(&self, name: &str, key: &str, value: &str) -> Result<()> {
        let key = validate_key(key)?;
        if value.chars().any(char::is_control) {
            return Err(Error::invalid("setting value must not contain control characters"));
        }
        let stored = match key.as_str() {
            "splice_mode" => {
                let m = value.trim().to_ascii_lowercase();
                if !matches!(m.as_str(), "strict" | "loose" | "desperate") {
                    return Err(Error::invalid(
                        "splice_mode must be 'strict', 'loose', or 'desperate'",
                    ));
                }
                m
            }
            "max_units" => {
                let n: i64 = value.trim().parse().map_err(|_| {
                    Error::invalid(format!(
                        "max_units must be an integer between {MIN_MAX_UNITS} and {MAX_MAX_UNITS}"
                    ))
                })?;
                if !(MIN_MAX_UNITS..=MAX_MAX_UNITS).contains(&n) {
                    return Err(Error::invalid(format!(
                        "max_units must be between {MIN_MAX_UNITS} and {MAX_MAX_UNITS} (default {DEFAULT_MAX_UNITS})"
                    )));
                }
                n.to_string()
            }
            _ => value.trim().to_string(),
        };

        let (_, db) = self.corpus_paths(name)?;
        let _guard = self.write_lock.lock().await;
        let mut conn = open_rw(&db).await?;
        let res = async {
            ensure_settings_table(&mut conn).await?;
            sqlx::query(
                "INSERT INTO settings (key, value) VALUES (?, ?)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )
            .bind(&key)
            .bind(&stored)
            .execute(&mut conn)
            .await?;
            Ok::<_, Error>(())
        }
        .await;
        let _ = conn.close().await;
        if res.is_ok() {
            self.invalidate(name);
        }
        res
    }

    /// Integrity and content diagnostics for a corpus.
    pub async fn diagnostics(&self, name: &str) -> Result<Diagnostics> {
        let (dir, db) = self.corpus_paths(name)?;
        let dict = load_corpus_userdict(self.root(), &dir);
        let mut conn = open_ro(&db).await?;
        let res = async {
            let clips = count(&mut conn, "SELECT count(*) FROM word_clips").await?;
            let words = count(&mut conn, "SELECT count(DISTINCT word) FROM word_clips").await?;
            let has_noises = table_exists(&mut conn, "noise_clips").await?;
            let noises = if has_noises {
                count(&mut conn, "SELECT count(*) FROM noise_clips").await?
            } else {
                0
            };
            let sources = count(&mut conn, "SELECT count(*) FROM sources").await?;
            let wc_cols = columns(&mut conn, "word_clips").await;
            let edited = if wc_cols.iter().any(|c| c == "edited") {
                count(
                    &mut conn,
                    "SELECT count(*) FROM word_clips WHERE COALESCE(edited, 0) != 0",
                )
                .await?
            } else {
                0
            };
            let recipes = if table_exists(&mut conn, "splice_recipes").await? {
                count(&mut conn, "SELECT count(*) FROM splice_recipes").await?
            } else {
                0
            };
            let has_boundary = table_exists(&mut conn, "boundary_reports").await?;
            let boundary_reports = if has_boundary {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COALESCE(SUM(count), 0) FROM boundary_reports",
                )
                .fetch_one(&mut conn)
                .await
                .unwrap_or(0)
            } else {
                0
            };

            let source_files: Vec<String> =
                sqlx::query_scalar("SELECT DISTINCT source_file FROM sources")
                    .fetch_all(&mut conn)
                    .await?;
            let mut indexed_files = HashSet::with_capacity(source_files.len() * 2);
            let mut files = BTreeSet::new();
            for sf in source_files {
                let norm = sf.replace('\\', "/");
                if let Some(base) = norm.rsplit('/').next() {
                    indexed_files.insert(base.to_string());
                }
                indexed_files.insert(norm);
                files.insert(sf);
            }
            {
                let rows: Vec<String> =
                    sqlx::query_scalar("SELECT DISTINCT source_file FROM word_clips")
                        .fetch_all(&mut conn)
                        .await?;
                files.extend(rows);
            }
            if has_noises {
                let rows: Vec<String> =
                    sqlx::query_scalar("SELECT DISTINCT source_file FROM noise_clips")
                        .fetch_all(&mut conn)
                        .await?;
                files.extend(rows);
            }
            let missing_files = files
                .into_iter()
                .filter(|rel| !resolve_in(&dir, rel).is_some_and(|p| p.is_file()))
                .collect();

            let mut unindexed_downloads = Vec::new();
            let downloads_dir = dir.join("downloads");
            if downloads_dir.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&downloads_dir) {
                    for entry in rd.flatten() {
                        if !entry.file_type().is_ok_and(|t| t.is_file()) {
                            continue;
                        }
                        let fname = entry.file_name().to_string_lossy().to_string();
                        if !indexed_files.contains(&fname)
                            && !indexed_files.contains(&format!("downloads/{fname}"))
                        {
                            unindexed_downloads.push(fname);
                        }
                    }
                    unindexed_downloads.sort();
                }
            }

            let mut invalid_clips = count(
                &mut conn,
                "SELECT count(*) FROM word_clips
                 WHERE start_time IS NULL OR end_time IS NULL
                    OR start_time < 0.0 OR end_time <= start_time
                    OR trim(word) = ''",
            )
            .await?;
            if has_noises {
                invalid_clips += count(
                    &mut conn,
                    "SELECT count(*) FROM noise_clips
                     WHERE start_time IS NULL OR end_time IS NULL
                        OR start_time < 0.0 OR end_time <= start_time
                        OR trim(word) = ''",
                )
                .await?;
            }

            let mut out_of_range = 0;
            if has_column(&mut conn, "sources", "duration").await {
                out_of_range += count(
                    &mut conn,
                    "SELECT count(*) FROM word_clips c
                     JOIN sources s ON s.id = c.source_id
                     WHERE s.duration > 0.0 AND c.end_time > s.duration + 1e-6",
                )
                .await?;
                if has_noises {
                    out_of_range += count(
                        &mut conn,
                        "SELECT count(*) FROM noise_clips c
                         JOIN sources s ON s.id = c.source_id
                         WHERE s.duration > 0.0 AND c.end_time > s.duration + 1e-6",
                    )
                    .await?;
                }
            }

            // Negative margins: non-positive duration or overlap with next clip in same source.
            let mut negative_margins = Vec::new();
            for r in sqlx::query(
                "SELECT id, source_id, word, start_time, end_time FROM word_clips WHERE end_time <= start_time",
            )
            .fetch_all(&mut conn)
            .await?
            {
                let start_time: f64 = r.get(3);
                let end_time: f64 = r.get(4);
                negative_margins.push(NegativeMargin {
                    id: r.get(0),
                    source_id: r.get(1),
                    word: r.get(2),
                    start_time,
                    end_time,
                    next_start: None,
                    margin: round4(end_time - start_time),
                    reason: "non-positive duration".to_string(),
                });
            }
            for r in sqlx::query(
                "SELECT id, source_id, word, start_time, end_time, next_start,
                        round(next_start - end_time, 4) AS margin
                 FROM (
                     SELECT id, source_id, word, start_time, end_time,
                            LEAD(start_time) OVER (PARTITION BY source_id ORDER BY start_time, id) AS next_start
                     FROM word_clips
                 )
                 WHERE next_start IS NOT NULL AND next_start < end_time",
            )
            .fetch_all(&mut conn)
            .await?
            {
                negative_margins.push(NegativeMargin {
                    id: r.get(0),
                    source_id: r.get(1),
                    word: r.get(2),
                    start_time: r.get(3),
                    end_time: r.get(4),
                    next_start: r.get(5),
                    margin: r.get(6),
                    reason: "overlaps next clip".to_string(),
                });
            }

            // Low-confidence clips: reported boundaries + very short durations (< 60ms).
            let mut low_confidence_clips = Vec::new();
            let mut seen_low = HashSet::new();
            if has_boundary {
                let has_kind = has_column(&mut conn, "boundary_reports", "kind").await;
                let sql = if has_kind {
                    "SELECT c.id, c.source_id, c.word, c.start_time, c.end_time,
                            GROUP_CONCAT(b.kind || ':' || b.count, ', ') AS reports
                     FROM boundary_reports b
                     JOIN word_clips c ON b.clip_id = c.id
                     GROUP BY c.id
                     ORDER BY c.id"
                } else {
                    "SELECT c.id, c.source_id, c.word, c.start_time, c.end_time,
                            'count:' || COALESCE(SUM(b.count), 0) AS reports
                     FROM boundary_reports b
                     JOIN word_clips c ON b.clip_id = c.id
                     GROUP BY c.id
                     ORDER BY c.id"
                };
                for r in sqlx::query(sql).fetch_all(&mut conn).await? {
                    let cid: i64 = r.get(0);
                    let reports: String = r.get(5);
                    seen_low.insert(cid);
                    low_confidence_clips.push(LowConfidenceClip {
                        id: cid,
                        source_id: r.get(1),
                        word: r.get(2),
                        start_time: r.get(3),
                        end_time: r.get(4),
                        reason: format!("boundary reports: {reports}"),
                    });
                }
            }
            for r in sqlx::query(
                "SELECT id, source_id, word, start_time, end_time
                 FROM word_clips
                 WHERE (end_time - start_time) < 0.06 AND (end_time - start_time) > 0
                 ORDER BY id",
            )
            .fetch_all(&mut conn)
            .await?
            {
                let cid: i64 = r.get(0);
                if seen_low.insert(cid) {
                    let start_time: f64 = r.get(3);
                    let end_time: f64 = r.get(4);
                    let dur = round4(end_time - start_time);
                    low_confidence_clips.push(LowConfidenceClip {
                        id: cid,
                        source_id: r.get(1),
                        word: r.get(2),
                        start_time,
                        end_time,
                        reason: format!("very short duration ({dur}s)"),
                    });
                }
            }

            let distinct_words: Vec<String> =
                sqlx::query_scalar("SELECT DISTINCT word FROM word_clips ORDER BY word")
                    .fetch_all(&mut conn)
                    .await?;
            let words_missing_pronunciations =
                find_missing_pronunciations(&distinct_words, dict.as_ref());

            let mut downvoted_clips = Vec::new();
            if table_exists(&mut conn, "splice_ratings").await? {
                for r in sqlx::query(
                    "SELECT s.clip_id, c.source_id, c.word, s.word AS target_word, s.score
                     FROM splice_ratings s
                     LEFT JOIN word_clips c ON s.clip_id = c.id
                     WHERE s.score < 0
                     ORDER BY s.score ASC, s.clip_id ASC",
                )
                .fetch_all(&mut conn)
                .await?
                {
                    downvoted_clips.push(DownvotedClip {
                        clip_id: r.get(0),
                        source_id: r.get(1),
                        clip_word: r.get(2),
                        target_word: r.get(3),
                        score: r.get(4),
                    });
                }
            }

            let mut aligned_clips = if table_exists(&mut conn, "clip_alignments").await? {
                count(&mut conn, "SELECT count(*) FROM clip_alignments").await?
            } else {
                0
            };
            if wc_cols.iter().any(|c| c == "phones") {
                let phone_aligned = count(
                    &mut conn,
                    "SELECT count(*) FROM word_clips WHERE phones IS NOT NULL AND phones != ''",
                )
                .await?;
                aligned_clips = aligned_clips.max(phone_aligned);
            }
            let alignment_coverage = round1(aligned_clips as f64 / clips.max(1) as f64 * 100.0);

            let (corpus_gop, schema_version) = if table_exists(&mut conn, "settings").await? {
                let gop: Option<String> =
                    sqlx::query_scalar("SELECT value FROM settings WHERE key = 'corpus_gop' LIMIT 1")
                        .fetch_optional(&mut conn)
                        .await?;
                let ver: Option<String> =
                    sqlx::query_scalar("SELECT value FROM settings WHERE key = 'schema_version' LIMIT 1")
                        .fetch_optional(&mut conn)
                        .await?;
                (
                    gop.and_then(|s| s.trim().parse().ok()).unwrap_or(25),
                    ver.and_then(|s| s.trim().parse().ok()).unwrap_or(0),
                )
            } else {
                (25, 0)
            };

            Ok::<_, Error>(Diagnostics {
                clips,
                words,
                noises,
                sources,
                edited,
                recipes,
                boundary_reports,
                missing_files,
                invalid_clips,
                out_of_range,
                unindexed_downloads,
                negative_margins,
                low_confidence_clips,
                words_missing_pronunciations,
                downvoted_clips,
                aligned_clips,
                alignment_coverage,
                corpus_gop,
                schema_version,
            })
        }
        .await;
        let _ = conn.close().await;
        res
    }

    /// Measure acoustic tone features (`clip_tone`) and compute k-means++ categories
    /// (`tone_categories`, `settings['tone_stats']`) using `ffmpeg` audio decoding.
    pub async fn measure_tone(
        &self,
        name: &str,
        source_id: Option<i64>,
        redo: bool,
    ) -> Result<MeasureToneReport> {
        self.measure_tone_with_decoder(name, source_id, redo, |path| {
            decode_audio_ffmpeg(path, tone::SR)
        })
        .await
    }

    /// Same as [`Self::measure_tone`], with an explicit mono 16 kHz `f32` audio decoder.
    pub async fn measure_tone_with_decoder<F>(
        &self,
        name: &str,
        source_id: Option<i64>,
        redo: bool,
        decode: F,
    ) -> Result<MeasureToneReport>
    where
        F: Fn(&Path) -> Result<Vec<f32>> + Send + Sync + 'static,
    {
        let (dir, db) = self.corpus_paths(name)?;
        let dict = load_corpus_userdict(self.root(), &dir);
        let decode = Arc::new(decode);
        let _guard = self.write_lock.lock().await;
        let mut conn = open_rw(&db).await?;

        let res = async {
            ensure_tone_tables(&mut conn).await?;

            let sources: Vec<(i64, String)> = if let Some(sid) = source_id {
                let rows: Vec<(i64, String)> =
                    sqlx::query_as("SELECT id, source_file FROM sources WHERE id = ? ORDER BY id")
                        .bind(sid)
                        .fetch_all(&mut conn)
                        .await?;
                if rows.is_empty() {
                    return Err(Error::not_found(format!("no such source {sid}")));
                }
                rows
            } else {
                sqlx::query_as("SELECT id, source_file FROM sources ORDER BY id")
                    .fetch_all(&mut conn)
                    .await?
            };

            let mut measured = 0usize;
            let mut failed_sources = 0usize;

            for (sid, rel) in sources {
                let clip_sql = if redo {
                    "SELECT id, word, start_time, end_time FROM word_clips WHERE source_id = ? ORDER BY start_time, id"
                } else {
                    "SELECT id, word, start_time, end_time FROM word_clips
                     WHERE source_id = ? AND id NOT IN (SELECT clip_id FROM clip_tone)
                     ORDER BY start_time, id"
                };
                let clip_rows: Vec<(i64, String, f64, f64)> = sqlx::query_as(clip_sql)
                    .bind(sid)
                    .fetch_all(&mut conn)
                    .await?;
                if clip_rows.is_empty() {
                    continue;
                }
                let Some(path) = resolve_in(&dir, &rel).filter(|p| p.is_file()) else {
                    failed_sources += 1;
                    continue;
                };
                let inputs: Vec<ToneClipInput> = clip_rows
                    .into_iter()
                    .map(|(id, word, start_time, end_time)| ToneClipInput {
                        id,
                        word,
                        start_time,
                        end_time,
                    })
                    .collect();

                let dec = Arc::clone(&decode);
                let dict_bg = dict.clone();
                let batch = tokio::task::spawn_blocking(move || -> Result<Vec<ToneMeasurement>> {
                    let samples = dec(&path)?;
                    if samples.is_empty() {
                        return Err(Error::invalid("decoded source audio is empty"));
                    }
                    let _scope = ytp_text::userdict::scope(dict_bg.as_ref());
                    Ok(tone::measure_source_samples(&samples, &inputs, |w| {
                        ytp_text::phoneme_count(w).unwrap_or(0)
                    }))
                })
                .await
                .map_err(Error::internal)?;

                let rows = match batch {
                    Ok(r) => r,
                    Err(_) => {
                        failed_sources += 1;
                        continue;
                    }
                };
                if rows.is_empty() {
                    continue;
                }
                let mut tx = conn.begin().await?;
                for row in &rows {
                    sqlx::query(
                        "INSERT OR REPLACE INTO clip_tone
                         (clip_id, pitch, pitch_start, pitch_end, movement, loudness, pace, brightness, category)
                         VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL)",
                    )
                    .bind(row.clip_id)
                    .bind(row.pitch)
                    .bind(row.pitch_start)
                    .bind(row.pitch_end)
                    .bind(row.movement)
                    .bind(row.loudness)
                    .bind(row.pace)
                    .bind(row.brightness)
                    .execute(&mut *tx)
                    .await?;
                }
                tx.commit().await?;
                measured += rows.len();
            }

            sqlx::query("DELETE FROM clip_tone WHERE clip_id NOT IN (SELECT id FROM word_clips)")
                .execute(&mut conn)
                .await?;

            let stored = sqlx::query(
                "SELECT clip_id, pitch, pitch_start, pitch_end, movement, loudness, pace, brightness
                 FROM clip_tone ORDER BY clip_id",
            )
            .fetch_all(&mut conn)
            .await?;

            if stored.is_empty() {
                sqlx::query("DELETE FROM tone_categories")
                    .execute(&mut conn)
                    .await?;
                return Ok(MeasureToneReport {
                    measured,
                    failed_sources,
                    categories: Vec::new(),
                });
            }

            let all_rows: Vec<ToneMeasurement> = stored
                .into_iter()
                .map(|r| ToneMeasurement {
                    clip_id: r.get(0),
                    pitch: r.get(1),
                    pitch_start: r.get(2),
                    pitch_end: r.get(3),
                    movement: r.get(4),
                    loudness: r.get(5),
                    pace: r.get(6),
                    brightness: r.get(7),
                })
                .collect();

            let stats = compute_statistics(&all_rows);
            let zs: Vec<_> = all_rows.iter().map(|r| standardize(r, &stats)).collect();
            let (labels, centres) = categorise(&zs, None, 0);
            let k = centres.len();
            let mut sizes = vec![0i64; k];
            for &lbl in &labels {
                sizes[lbl] += 1;
            }

            let mut categories = Vec::with_capacity(k);
            let stats_map: BTreeMap<&String, &[f64; 2]> = stats.iter().collect();
            let stats_json = serde_json::to_string(&stats_map).map_err(Error::internal)?;

            let mut tx = conn.begin().await?;
            sqlx::query(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('tone_stats', ?)",
            )
            .bind(&stats_json)
            .execute(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM tone_categories")
                .execute(&mut *tx)
                .await?;

            for (j, centroid) in centres.iter().enumerate() {
                let cname = category_name(centroid);
                let rounded: Vec<f64> = centroid.iter().map(|&v| round4(v)).collect();
                let centroid_json = serde_json::to_string(&rounded).map_err(Error::internal)?;
                let size = sizes[j];
                sqlx::query(
                    "INSERT INTO tone_categories (id, name, centroid, size) VALUES (?, ?, ?, ?)",
                )
                .bind(j as i64)
                .bind(&cname)
                .bind(&centroid_json)
                .bind(size)
                .execute(&mut *tx)
                .await?;
                categories.push(ToneCategorySummary {
                    id: j as i64,
                    name: cname,
                    centroid: rounded,
                    size,
                });
            }

            for (row, &lbl) in all_rows.iter().zip(&labels) {
                sqlx::query("UPDATE clip_tone SET category = ? WHERE clip_id = ?")
                    .bind(lbl as i64)
                    .bind(row.clip_id)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;

            Ok::<_, Error>(MeasureToneReport {
                measured,
                failed_sources,
                categories,
            })
        }
        .await;

        let _ = conn.close().await;
        if res.is_ok() {
            self.invalidate(name);
        }
        res
    }

    /// Detect non-verbal bursts in inter-word gaps using `ffmpeg` `s16le` audio decoding,
    /// optionally writing them to `noise_clips` when `apply` is `true`.
    pub async fn find_noises(
        &self,
        name: &str,
        source_id: Option<i64>,
        apply: bool,
        label: Option<&str>,
        min_dur: f64,
    ) -> Result<FindNoisesReport> {
        self.find_noises_with_decoder(name, source_id, apply, label, min_dur, |path| {
            decode_s16_as_f32_ffmpeg(path, noise::SR)
        })
        .await
    }

    /// Same as [`Self::find_noises`], with an explicit mono 16 kHz `int16`-scale decoder.
    pub async fn find_noises_with_decoder<F>(
        &self,
        name: &str,
        source_id: Option<i64>,
        apply: bool,
        label: Option<&str>,
        min_dur: f64,
    decode_s16: F,
    ) -> Result<FindNoisesReport>
    where
        F: Fn(&Path) -> Result<Vec<f32>> + Send + Sync + 'static,
    {
        if !min_dur.is_finite() || min_dur < 0.0 {
            return Err(Error::invalid("min_dur must be finite and >= 0"));
        }
        let clean_label = match label.map(str::trim).filter(|s| !s.is_empty()) {
            Some(l) => Some(validate_word(l)?),
            None => None,
        };
        let (dir, db) = self.corpus_paths(name)?;
        let decode_s16 = Arc::new(decode_s16);

        let _write_guard = if apply {
            Some(self.write_lock.lock().await)
        } else {
            None
        };
        let mut conn = if apply {
            open_rw(&db).await?
        } else {
            open_ro(&db).await?
        };

        let res = async {
            if apply {
                ensure_noise_table(&mut conn).await?;
                if let Some(sid) = source_id {
                    sqlx::query("DELETE FROM noise_clips WHERE source_id = ?")
                        .bind(sid)
                        .execute(&mut conn)
                        .await?;
                } else {
                    sqlx::query("DELETE FROM noise_clips")
                        .execute(&mut conn)
                        .await?;
                }
            }

            let sources: Vec<(i64, String)> = if let Some(sid) = source_id {
                let rows: Vec<(i64, String)> =
                    sqlx::query_as("SELECT id, source_file FROM sources WHERE id = ? ORDER BY id")
                        .bind(sid)
                        .fetch_all(&mut conn)
                        .await?;
                if rows.is_empty() {
                    return Err(Error::not_found(format!("no such source {sid}")));
                }
                rows
            } else {
                sqlx::query_as("SELECT id, source_file FROM sources ORDER BY id")
                    .fetch_all(&mut conn)
                    .await?
            };

            let mut total = 0usize;
            let mut reports = Vec::with_capacity(sources.len());

            for (sid, rel) in sources {
                let words: Vec<(f64, f64)> = sqlx::query_as(
                    "SELECT start_time, end_time FROM word_clips WHERE source_id = ? ORDER BY start_time, id",
                )
                .bind(sid)
                .fetch_all(&mut conn)
                .await?;
                if words.len() < 2 {
                    continue;
                }
                let Some(path) = resolve_in(&dir, &rel).filter(|p| p.is_file()) else {
                    continue;
                };

                let dec = Arc::clone(&decode_s16);
                let lbl = clean_label.clone();
                let detections = tokio::task::spawn_blocking(move || -> Result<Vec<noise::NoiseDetection>> {
                    let samples = dec(&path)?;
                    Ok(noise::detect_noises_in_gaps(
                        &samples,
                        &words,
                        lbl.as_deref(),
                        min_dur,
                    ))
                })
                .await
                .map_err(Error::internal)??;

                if apply && !detections.is_empty() {
                    let mut tx = conn.begin().await?;
                    for d in &detections {
                        sqlx::query(
                            "INSERT INTO noise_clips (source_id, word, start_time, end_time, source_file)
                             VALUES (?, ?, ?, ?, ?)",
                        )
                        .bind(sid)
                        .bind(&d.word)
                        .bind(d.start_time)
                        .bind(d.end_time)
                        .bind(&rel)
                        .execute(&mut *tx)
                        .await?;
                    }
                    tx.commit().await?;
                }

                let clicks = detections.iter().filter(|d| d.word == "click").count();
                let spews = detections.len().saturating_sub(clicks);
                total += detections.len();
                reports.push(NoiseSourceReport {
                    source_id: sid,
                    found: detections.len(),
                    clicks,
                    spews,
                    noises: detections,
                });
            }

            Ok::<_, Error>(FindNoisesReport {
                total,
                applied: apply,
                sources: reports,
            })
        }
        .await;

        let _ = conn.close().await;
        if apply && res.is_ok() {
            self.invalidate(name);
        }
        res
    }

    /// Every saved splice recipe in `splice_recipes`.
    pub async fn list_recipes(&self, name: &str) -> Result<Vec<RecipeEntry>> {
        let (_, db) = self.corpus_paths(name)?;
        let mut conn = open_ro(&db).await?;
        let res = async {
            if !table_exists(&mut conn, "splice_recipes").await? {
                return Ok(Vec::new());
            }
            let rows: Vec<(String, String)> =
                sqlx::query_as("SELECT word, recipe FROM splice_recipes ORDER BY word")
                    .fetch_all(&mut conn)
                    .await?;
            Ok::<_, Error>(
                rows.into_iter()
                    .map(|(word, recipe)| RecipeEntry {
                        word,
                        groups: serde_json::from_str(&recipe).unwrap_or(Value::Null),
                    })
                    .collect(),
            )
        }
        .await;
        let _ = conn.close().await;
        res
    }

    /// Upsert a splice recipe into `splice_recipes`.
    pub async fn save_recipe(&self, name: &str, word: &str, groups_json: &str) -> Result<()> {
        let key = validate_word(word)?.to_lowercase();
        let (_, db) = self.corpus_paths(name)?;
        let _guard = self.write_lock.lock().await;
        let mut conn = open_rw(&db).await?;
        let res = async {
            ensure_recipes_table(&mut conn).await?;
            // Delete-then-insert avoids requiring a pre-existing PK/unique index on older DBs.
            let mut tx = conn.begin().await?;
            sqlx::query("DELETE FROM splice_recipes WHERE lower(word) = ?")
                .bind(&key)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO splice_recipes (word, recipe) VALUES (?, ?)")
                .bind(&key)
                .bind(groups_json)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok::<_, Error>(())
        }
        .await;
        let _ = conn.close().await;
        if res.is_ok() {
            self.invalidate(name);
        }
        res
    }

    /// Delete a saved splice recipe from `splice_recipes`.
    pub async fn delete_recipe(&self, name: &str, word: &str) -> Result<()> {
        let key = validate_word(word)?.to_lowercase();
        let (_, db) = self.corpus_paths(name)?;
        let _guard = self.write_lock.lock().await;
        let mut conn = open_rw(&db).await?;
        let res = async {
            ensure_recipes_table(&mut conn).await?;
            let done = sqlx::query("DELETE FROM splice_recipes WHERE lower(word) = ?")
                .bind(&key)
                .execute(&mut conn)
                .await?;
            if done.rows_affected() == 0 {
                return Err(Error::not_found("no such recipe"));
            }
            Ok::<_, Error>(())
        }
        .await;
        let _ = conn.close().await;
        if res.is_ok() {
            self.invalidate(name);
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Limits;
    use tempfile::TempDir;

    async fn setup_store() -> (TempDir, CorpusStore, PathBuf) {
        let dir = TempDir::new().unwrap();
        let corpora_root = dir.path().join("corpora");
        let cdir = corpora_root.join("test-corpus");
        std::fs::create_dir_all(cdir.join("downloads")).unwrap();
        std::fs::write(cdir.join("downloads/v1.mp4"), b"dummy video").unwrap();
        std::fs::write(cdir.join("downloads/unindexed.mp4"), b"extra video").unwrap();

        let db = cdir.join(DB_NAME);
        let mut conn = SqliteConnection::connect(&format!("sqlite://{}?mode=rwc", db.display()))
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE sources (id INTEGER PRIMARY KEY, video_id TEXT NOT NULL, source_file TEXT NOT NULL, title TEXT)",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE word_clips (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                source_id INTEGER NOT NULL,
                word TEXT NOT NULL,
                start_time REAL NOT NULL,
                end_time REAL NOT NULL,
                source_file TEXT NOT NULL,
                edited INTEGER DEFAULT 0,
                phones TEXT
            )",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        sqlx::query("INSERT INTO sources (id, video_id, source_file, title) VALUES (1, 'v1', 'downloads/v1.mp4', 'One')")
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO word_clips (id, source_id, word, start_time, end_time, source_file, phones) VALUES
             (1, 1, 'hello', 0.10, 0.45, 'downloads/v1.mp4', '[[\"HH\",0.01,0.08],[\"OW\",0.20,0.34]]'),
             (2, 1, 'xqzvpw', 0.40, 0.44, 'downloads/v1.mp4', NULL),
             (3, 1, 'world', 2.00, 2.50, 'downloads/v1.mp4', NULL)",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        conn.close().await.unwrap();

        let store = CorpusStore::open(&corpora_root, Limits::default()).unwrap();
        (dir, store, cdir)
    }

    #[tokio::test]
    async fn ratings_reports_settings_locate_and_diagnostics() {
        let (_tmp, store, _cdir) = setup_store().await;
        let name = "test-corpus";

        // Ratings CRUD + zero deletes.
        let r1 = store.set_clip_rating(name, "hello", 1, -2).await.unwrap();
        assert_eq!(
            r1,
            vec![ClipRating {
                word: "hello".into(),
                score: -2
            }]
        );
        let r2 = store.set_clip_rating(name, "hello", 1, 0).await.unwrap();
        assert!(r2.is_empty());
        store.set_clip_rating(name, "hello", 1, -1).await.unwrap();

        // Boundary reports + fault validation.
        assert!(store
            .add_boundary_report(name, 1, "bad fault", Some("hello"))
            .await
            .is_err());
        assert_eq!(
            store
                .add_boundary_report(name, 2, "starts late", Some("xqzvpw"))
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .add_boundary_report(name, 2, "starts late", None)
                .await
                .unwrap(),
            2
        );

        // Settings validation & round-trip.
        assert_eq!(store.get_setting(name, "splice_mode").await.unwrap(), None);
        assert!(store.set_setting(name, "splice_mode", "bogus").await.is_err());
        assert!(store.set_setting(name, "max_units", "99").await.is_err());
        store
            .set_setting(name, "splice_mode", "LOOSE")
            .await
            .unwrap();
        store.set_setting(name, "max_units", "12").await.unwrap();
        assert_eq!(
            store.get_setting(name, "splice_mode").await.unwrap(),
            Some("loose".into())
        );
        assert_eq!(
            store.get_setting(name, "max_units").await.unwrap(),
            Some("12".into())
        );

        // Locate clip.
        let loc = store.locate_clip(name, 1).await.unwrap().unwrap();
        assert_eq!(loc.word, "hello");
        assert_eq!(loc.kind, "word");
        assert!(store.locate_clip(name, 999).await.unwrap().is_none());

        // Enriched clips flags, ratings, aligned, gap_after.
        let clips = store.clips(name, Some(1), None, "word", 50, 0).await.unwrap();
        assert_eq!(clips.len(), 3);
        assert!(clips[0].aligned);
        assert_eq!(clips[0].gap_after, Some(-0.05));
        assert!(clips[0].flags.contains(&"overlaps next".to_string()));
        assert!(clips[0].flags.contains(&"downvoted".to_string()));
        assert!(!clips[1].aligned);
        assert!(clips[1].flags.contains(&"very short".to_string()));
        assert!(clips[1].flags.contains(&"no pronunciation".to_string()));
        assert!(clips[1].flags.contains(&"reported: starts late ×2".to_string()));
        assert!(clips[2].flags.contains(&"not aligned".to_string()));

        // Enriched diagnostics.
        let diag = store.diagnostics(name).await.unwrap();
        assert_eq!(diag.unindexed_downloads, vec!["unindexed.mp4"]);
        assert_eq!(diag.negative_margins.len(), 1);
        assert_eq!(diag.negative_margins[0].id, 1);
        assert_eq!(diag.low_confidence_clips.len(), 1);
        assert_eq!(diag.low_confidence_clips[0].id, 2);
        assert_eq!(diag.words_missing_pronunciations, vec!["xqzvpw"]);
        assert_eq!(diag.downvoted_clips.len(), 1);
        assert_eq!(diag.downvoted_clips[0].clip_id, 1);
        assert_eq!(diag.aligned_clips, 1);
        assert_eq!(diag.alignment_coverage, 33.3);
        assert_eq!(diag.corpus_gop, 25);

        // Updating clip 1 shifts phones & invalidates if outside or renamed.
        let shifted = store
            .update_clip(name, 1, "word", "hello", 0.12, 0.45)
            .await
            .unwrap();
        assert!(shifted.edited);
        assert!(shifted.aligned);
        let moved_far = store
            .update_clip(name, 1, "word", "hello", 0.30, 0.45)
            .await
            .unwrap();
        assert!(!moved_far.aligned);
    }

    #[tokio::test]
    async fn measure_tone_and_find_noises_with_synthetic_audio() {
        let (_tmp, store, _cdir) = setup_store().await;
        let name = "test-corpus";

        // Test find_noises_with_decoder.
        let mut s16 = vec![0.0f32; noise::SR as usize * 3];
        let lo = (0.90 * noise::SR as f64) as usize;
        let hi = (1.02 * noise::SR as f64) as usize;
        for (i, slot) in s16.iter_mut().enumerate().take(hi).skip(lo) {
            *slot = 3500.0 * (i as f32 * 0.3).sin();
        }
        let s16_clone = s16.clone();
        let noise_rep = store
            .find_noises_with_decoder(name, Some(1), true, None, 0.0, move |_| Ok(s16_clone.clone()))
            .await
            .unwrap();
        assert_eq!(noise_rep.total, 1);
        assert!(noise_rep.applied);
        let stored_noises = store.clips(name, Some(1), None, "noise", 20, 0).await.unwrap();
        assert_eq!(stored_noises.len(), 1);
        assert_eq!(stored_noises[0].word, "click");
        assert!(store.locate_clip(name, stored_noises[0].id).await.unwrap().is_some());

        // Test measure_tone_with_decoder.
        let mut f32_audio = vec![0.0f32; tone::SR as usize * 3];
        for (idx, v) in f32_audio.iter_mut().enumerate() {
            let t = idx as f64 / tone::SR as f64;
            let f = if t < 1.0 { 160.0 } else { 260.0 };
            *v = 0.4 * (2.0 * std::f64::consts::PI * f * t).sin() as f32;
        }
        let tone_rep = store
            .measure_tone_with_decoder(name, None, true, move |_| Ok(f32_audio.clone()))
            .await
            .unwrap();
        assert_eq!(tone_rep.measured, 3);
        assert_eq!(tone_rep.failed_sources, 0);
        assert_eq!(tone_rep.categories.len(), 2);
        assert!(store.get_setting(name, "tone_stats").await.unwrap().is_some());
    }
}
