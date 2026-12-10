//! Everything the generator reads from a corpus database, loaded into memory
//! in one go (as `_pool` does in the Python app). Each table is read on its
//! own: a corpus made before one of them existed is an empty table, not an
//! error.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use sqlx::sqlite::SqliteConnection;
use sqlx::Row;
use ytp_core::Result;

use crate::{open_ro, CorpusStore, DB_NAME};

/// One `word_clips` / `noise_clips` row.
#[derive(Debug, Clone)]
pub struct ClipRow {
    pub id: i64,
    pub source_id: i64,
    pub word: String,
    pub start_time: f64,
    pub end_time: f64,
    /// As stored: relative to the corpus directory.
    pub source_file: String,
    pub edited: bool,
    /// JSON `[[phone, start, end], ...]`, seconds from `start_time`.
    pub phones: Option<String>,
}

/// One `clip_tone` row, features in `prosody::FEATURES` order.
#[derive(Debug, Clone)]
pub struct ToneRow {
    pub clip_id: i64,
    pub features: [Option<f64>; 7],
    pub category: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct CorpusData {
    pub name: String,
    pub dir: PathBuf,
    /// `ORDER BY source_id, start_time`.
    pub clips: Vec<ClipRow>,
    pub noises: Vec<ClipRow>,
    /// `(word, clip_id, score)`
    pub ratings: Vec<(String, i64, i64)>,
    /// `(clip_id, total reports)`
    pub boundary_reports: Vec<(i64, i64)>,
    pub titles: HashMap<i64, String>,
    pub settings: HashMap<String, String>,
    pub tone: Vec<ToneRow>,
    /// Raw JSON `[[char, start, end], ...]` per clip id.
    pub alignments: HashMap<i64, String>,
    /// `(word, recipe JSON)` from `splice_recipes`.
    pub recipes: Vec<(String, String)>,
    /// Text of `<data>/pronunciations.csv` (every corpus).
    pub shared_pronunciations: Option<String>,
    /// Text of the corpus's own `pronunciations.csv`.
    pub pronunciations: Option<String>,
}

/// What a built pool depends on: the database and both pronunciation files.
pub type Version = [Option<std::time::SystemTime>; 3];

pub const TONE_FEATURES: [&str; 7] = [
    "pitch",
    "pitch_start",
    "pitch_end",
    "movement",
    "loudness",
    "pace",
    "brightness",
];

#[inline]
fn has_drive_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// `p`, a stored path, made absolute against the corpus directory `base`.
/// `None` when it leads outside it (a bundle is untrusted input).
pub fn resolve_in(base: &Path, p: &str) -> Option<PathBuf> {
    let rel = p.replace('\\', "/");
    if has_drive_prefix(&rel) {
        return None;
    }
    let mut out = base.to_path_buf();
    let depth0 = out.components().count();
    for c in Path::new(&rel).components() {
        match c {
            Component::Normal(s) => {
                if out.components().count() == depth0
                    && s.to_str().is_some_and(has_drive_prefix)
                {
                    return None;
                }
                out.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if out.components().count() <= depth0 {
                    return None;
                }
                out.pop();
            }
            // Absolute paths and drive prefixes are outside the corpus.
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    // A symlink may still lead out: check where it really goes.
    if let (Ok(real), Ok(root)) = (out.canonicalize(), base.canonicalize()) {
        if !real.starts_with(&root) {
            return None;
        }
    }
    Some(out)
}

pub(crate) async fn apply_read_pragmas(conn: &mut SqliteConnection) {
    for sql in [
        "PRAGMA mmap_size = 268435456",
        "PRAGMA cache_size = -65536",
        "PRAGMA temp_store = MEMORY",
    ] {
        let _ = sqlx::query(sql).execute(&mut *conn).await;
    }
}

async fn table_count(conn: &mut SqliteConnection, table: &str) -> usize {
    let sql = format!("SELECT count(*) FROM {table}");
    sqlx::query_scalar::<_, i64>(&sql)
        .fetch_one(&mut *conn)
        .await
        .ok()
        .map_or(0, |n| n.max(0) as usize)
}

async fn clip_rows(
    conn: &mut SqliteConnection,
    table: &str,
    has_edited: bool,
    has_phones: bool,
    ordered: bool,
) -> Vec<ClipRow> {
    let expected = table_count(conn, table).await;
    let sql = format!(
        "SELECT id, source_id, word, start_time, end_time, source_file, {}, {} FROM {table}{}",
        if has_edited { "COALESCE(edited, 0)" } else { "0" },
        if has_phones { "phones" } else { "NULL" },
        if ordered { " ORDER BY source_id, start_time" } else { "" },
    );
    let Ok(rows) = sqlx::query(&sql).fetch_all(&mut *conn).await else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(rows.len().max(expected));
    for r in &rows {
        if let (Ok(id), Ok(source_id), Ok(word), Ok(start_time), Ok(end_time), Ok(source_file)) = (
            r.try_get(0),
            r.try_get(1),
            r.try_get(2),
            r.try_get(3),
            r.try_get(4),
            r.try_get(5),
        ) {
            out.push(ClipRow {
                id,
                source_id,
                word,
                start_time,
                end_time,
                source_file,
                edited: r.try_get::<i64, _>(6).unwrap_or(0) != 0,
                phones: r.try_get::<Option<String>, _>(7).ok().flatten(),
            });
        }
    }
    out
}

pub(crate) async fn columns(conn: &mut SqliteConnection, table: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
        .bind(table)
        .fetch_all(&mut *conn)
        .await
        .unwrap_or_default()
}

pub const PRONUNCIATIONS: &str = "pronunciations.csv";

impl CorpusStore {
    fn shared_pronunciations_path(&self) -> Option<PathBuf> {
        self.root().parent().map(|p| p.join(PRONUNCIATIONS))
    }

    /// Modification times of everything corpus `name` is built from; a pool
    /// built for one version is stale once this changes.
    pub fn version(&self, name: &str) -> Option<Version> {
        crate::validate_name(name).ok()?;
        let dir = self.dir(name);
        let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let db = mtime(&dir.join(DB_NAME))?;
        Some([
            Some(db),
            mtime(&dir.join(PRONUNCIATIONS)),
            self.shared_pronunciations_path().and_then(|p| mtime(&p)),
        ])
    }

    /// Read corpus `name` into memory.
    pub async fn load(&self, name: &str) -> Result<CorpusData> {
        crate::validate_name(name).map_err(|_| ytp_core::Error::not_found("no such corpus"))?;
        let dir = self.dir(name);
        let db = dir.join(DB_NAME);
        if !db.is_file() {
            return Err(ytp_core::Error::not_found("no such corpus"));
        }
        let mut conn = open_ro(&db).await?;
        let mut data = read_all(&mut conn, name, dir.clone()).await;
        use sqlx::Connection;
        let _ = conn.close().await;
        data.pronunciations = read_text(&dir.join(PRONUNCIATIONS));
        data.shared_pronunciations = self.shared_pronunciations_path().and_then(|p| read_text(&p));
        Ok(data)
    }
}

fn read_text(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

async fn read_all(conn: &mut SqliteConnection, name: &str, dir: PathBuf) -> CorpusData {
    apply_read_pragmas(conn).await;
    let wc = columns(conn, "word_clips").await;
    let clips = clip_rows(
        conn,
        "word_clips",
        wc.iter().any(|c| c == "edited"),
        wc.iter().any(|c| c == "phones"),
        true,
    )
    .await;
    let noises = clip_rows(conn, "noise_clips", false, false, false).await;

    let rating_rows = sqlx::query("SELECT word, clip_id, score FROM splice_ratings")
        .fetch_all(&mut *conn)
        .await
        .unwrap_or_default();
    let mut ratings = Vec::with_capacity(rating_rows.len());
    for r in &rating_rows {
        if let (Ok(w), Ok(c), Ok(s)) = (r.try_get(0), r.try_get(1), r.try_get(2)) {
            ratings.push((w, c, s));
        }
    }

    let report_rows = sqlx::query(
        "SELECT clip_id, SUM(count) AS n FROM boundary_reports GROUP BY clip_id",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap_or_default();
    let mut boundary_reports = Vec::with_capacity(report_rows.len());
    for r in &report_rows {
        if let (Ok(c), Ok(n)) = (r.try_get(0), r.try_get(1)) {
            boundary_reports.push((c, n));
        }
    }

    let title_rows = sqlx::query("SELECT id, title FROM sources")
        .fetch_all(&mut *conn)
        .await
        .unwrap_or_default();
    let mut titles = HashMap::with_capacity(title_rows.len());
    for r in &title_rows {
        if let (Ok(id), Ok(title)) = (r.try_get::<i64, _>(0), r.try_get::<String, _>(1)) {
            titles.insert(id, title);
        }
    }

    let setting_rows = sqlx::query("SELECT key, value FROM settings")
        .fetch_all(&mut *conn)
        .await
        .unwrap_or_default();
    let mut settings = HashMap::with_capacity(setting_rows.len());
    for r in &setting_rows {
        if let (Ok(k), Ok(v)) = (r.try_get::<String, _>(0), r.try_get::<String, _>(1)) {
            settings.insert(k, v);
        }
    }

    let tone_rows = sqlx::query(&format!(
        "SELECT clip_id, {}, category FROM clip_tone",
        TONE_FEATURES.join(", ")
    ))
    .fetch_all(&mut *conn)
    .await
    .unwrap_or_default();
    let mut tone = Vec::with_capacity(tone_rows.len());
    for r in &tone_rows {
        let Ok(clip_id) = r.try_get(0) else { continue };
        let mut features = [None; 7];
        for (i, f) in features.iter_mut().enumerate() {
            *f = r.try_get::<Option<f64>, _>(i + 1).ok().flatten();
        }
        tone.push(ToneRow {
            clip_id,
            features,
            category: r.try_get::<Option<i64>, _>(8).ok().flatten(),
        });
    }

    let align_rows = sqlx::query("SELECT clip_id, alignment FROM clip_alignments")
        .fetch_all(&mut *conn)
        .await
        .unwrap_or_default();
    let mut alignments = HashMap::with_capacity(align_rows.len());
    for r in &align_rows {
        if let (Ok(id), Ok(al)) = (r.try_get::<i64, _>(0), r.try_get::<String, _>(1)) {
            alignments.insert(id, al);
        }
    }

    let recipe_rows = sqlx::query("SELECT word, recipe FROM splice_recipes")
        .fetch_all(&mut *conn)
        .await
        .unwrap_or_default();
    let mut recipes = Vec::with_capacity(recipe_rows.len());
    for r in &recipe_rows {
        if let (Ok(w), Ok(rec)) = (r.try_get::<String, _>(0), r.try_get::<String, _>(1)) {
            recipes.push((w, rec));
        }
    }

    CorpusData {
        name: name.to_string(),
        dir,
        clips,
        noises,
        ratings,
        boundary_reports,
        titles,
        settings,
        tone,
        alignments,
        recipes,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_inside_only() {
        let base = std::env::temp_dir();
        assert_eq!(
            resolve_in(&base, "downloads\\a.mp4"),
            Some(base.join("downloads").join("a.mp4"))
        );
        assert_eq!(resolve_in(&base, "a/../b.mp4"), Some(base.join("b.mp4")));
        assert_eq!(resolve_in(&base, "../x.mp4"), None);
        assert_eq!(resolve_in(&base, "a/../../x.mp4"), None);
        assert_eq!(resolve_in(&base, "/etc/passwd"), None);
        assert_eq!(resolve_in(&base, "C:/Windows/x.mp4"), None);
        assert_eq!(resolve_in(&base, "C:\\Windows\\x.mp4"), None);
        assert_eq!(resolve_in(&base, "c:foo.mp4"), None);
        assert_eq!(resolve_in(&base, "./C:/Windows/x.mp4"), None);
    }
}
