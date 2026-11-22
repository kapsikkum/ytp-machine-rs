//! Corpus editor database operations: browsing sources/clips, editing clips,
//! diagnostics, and splice recipes.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;
use sqlx::sqlite::SqliteConnection;
use sqlx::{Connection, Row};
use ytp_core::{Error, Result};

use crate::data::{columns, resolve_in};
use crate::{count, open_ro, open_rw, validate_name, CorpusStore, DB_NAME};

#[derive(Debug, Clone, Serialize)]
pub struct SourceSummary {
    pub id: i64,
    pub title: Option<String>,
    pub file: String,
    pub clips: i64,
    pub noises: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClipEntry {
    pub id: i64,
    pub source_id: i64,
    pub word: String,
    pub start_time: f64,
    pub end_time: f64,
    pub source_file: String,
    pub edited: bool,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize)]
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
}

#[derive(Debug, Clone, Serialize)]
pub struct RecipeEntry {
    pub word: String,
    pub groups: Value,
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

async fn has_edited(conn: &mut SqliteConnection, table: &str) -> bool {
    columns(conn, table).await.iter().any(|c| c == "edited")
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
    if !columns(conn, "sources").await.iter().any(|c| c == "duration") {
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
    if !columns(conn, "sources").await.iter().any(|c| c == "duration") {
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

async fn fetch_clip(
    conn: &mut SqliteConnection,
    table: &str,
    kind: &str,
    edited_col: bool,
    id: i64,
) -> Result<Option<ClipEntry>> {
    let sql = format!(
        "SELECT id, source_id, word, start_time, end_time, source_file, {} FROM {table} WHERE id = ?",
        if edited_col { "COALESCE(edited, 0)" } else { "0" },
    );
    let row = sqlx::query(&sql).bind(id).fetch_optional(&mut *conn).await?;
    Ok(row.map(|r| ClipEntry {
        id: r.get(0),
        source_id: r.get(1),
        word: r.get(2),
        start_time: r.get(3),
        end_time: r.get(4),
        source_file: r.get(5),
        edited: r.get::<i64, _>(6) != 0,
        kind: kind.to_string(),
    }))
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
        let (_, db) = self.corpus_paths(name)?;
        let limit = limit.min(2000) as i64;
        let offset = offset as i64;
        let pattern = like_pattern(q);
        let mut conn = open_ro(&db).await?;
        let res = async {
            let has_noises = table_exists(&mut conn, "noise_clips").await?;
            if kind == "noise" && !has_noises {
                return Ok(Vec::new());
            }
            let wc_edited = if has_edited(&mut conn, "word_clips").await {
                "COALESCE(edited, 0)"
            } else {
                "0"
            };
            let nc_edited = if has_noises && has_edited(&mut conn, "noise_clips").await {
                "COALESCE(edited, 0)"
            } else {
                "0"
            };
            let sql = match (kind, has_noises) {
                ("word", _) | ("all", false) => format!(
                    "SELECT id, source_id, word, start_time, end_time, source_file, {wc_edited} AS edited, 'word' AS kind
                     FROM word_clips
                     WHERE (?1 IS NULL OR source_id = ?1)
                       AND (?2 IS NULL OR word LIKE ?2 ESCAPE '\\')
                     ORDER BY source_id, start_time, id
                     LIMIT ?3 OFFSET ?4"
                ),
                ("noise", true) => format!(
                    "SELECT id, source_id, word, start_time, end_time, source_file, {nc_edited} AS edited, 'noise' AS kind
                     FROM noise_clips
                     WHERE (?1 IS NULL OR source_id = ?1)
                       AND (?2 IS NULL OR word LIKE ?2 ESCAPE '\\')
                     ORDER BY source_id, start_time, id
                     LIMIT ?3 OFFSET ?4"
                ),
                ("all", true) => format!(
                    "SELECT id, source_id, word, start_time, end_time, source_file, edited, kind FROM (
                        SELECT id, source_id, word, start_time, end_time, source_file, {wc_edited} AS edited, 'word' AS kind
                        FROM word_clips
                        WHERE (?1 IS NULL OR source_id = ?1)
                          AND (?2 IS NULL OR word LIKE ?2 ESCAPE '\\')
                        UNION ALL
                        SELECT id, source_id, word, start_time, end_time, source_file, {nc_edited} AS edited, 'noise' AS kind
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
            Ok::<_, Error>(
                rows.into_iter()
                    .map(|r| ClipEntry {
                        id: r.get(0),
                        source_id: r.get(1),
                        word: r.get(2),
                        start_time: r.get(3),
                        end_time: r.get(4),
                        source_file: r.get(5),
                        edited: r.get::<i64, _>(6) != 0,
                        kind: r.get(7),
                    })
                    .collect(),
            )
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
        let (_, db) = self.corpus_paths(name)?;
        let _guard = self.write_lock.lock().await;
        let mut conn = open_rw(&db).await?;
        let res = async {
            if kind == "noise" {
                ensure_noise_table(&mut conn).await?;
            }
            if let Some(duration) = clip_source_duration(&mut conn, table, id).await? {
                check_span_in_source(start_time, end_time, duration)?;
            }
            let edited_col = has_edited(&mut conn, table).await;
            let sql = if edited_col {
                format!(
                    "UPDATE {table} SET word = ?, start_time = ?, end_time = ?, edited = 1 WHERE id = ?"
                )
            } else {
                format!("UPDATE {table} SET word = ?, start_time = ?, end_time = ? WHERE id = ?")
            };
            let done = sqlx::query(&sql)
                .bind(&word)
                .bind(start_time)
                .bind(end_time)
                .bind(id)
                .execute(&mut conn)
                .await?;
            if done.rows_affected() == 0 {
                return Err(Error::not_found("no such clip"));
            }
            fetch_clip(&mut conn, table, kind, edited_col, id)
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
        let (_, db) = self.corpus_paths(name)?;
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
            let edited_col = has_edited(&mut conn, table).await;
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
            Ok::<_, Error>(ClipEntry {
                id,
                source_id,
                word,
                start_time,
                end_time,
                source_file,
                edited: edited_col,
                kind: kind.to_string(),
            })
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
            let edited = if has_edited(&mut conn, "word_clips").await {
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
            let boundary_reports = if table_exists(&mut conn, "boundary_reports").await? {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COALESCE(SUM(count), 0) FROM boundary_reports",
                )
                .fetch_one(&mut conn)
                .await
                .unwrap_or(0)
            } else {
                0
            };

            let mut files = BTreeSet::new();
            for sql in [
                "SELECT DISTINCT source_file FROM sources",
                "SELECT DISTINCT source_file FROM word_clips",
            ] {
                let rows: Vec<String> = sqlx::query_scalar(sql).fetch_all(&mut conn).await?;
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
            if columns(&mut conn, "sources").await.iter().any(|c| c == "duration") {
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
            })
        }
        .await;
        let _ = conn.close().await;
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
