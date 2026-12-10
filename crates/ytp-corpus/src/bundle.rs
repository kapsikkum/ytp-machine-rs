//! Safe extraction of a corpus bundle (`.tar.zst`), mirroring the Python
//! app's `scripts/corpus.py` rules: only the known corpus layout, only
//! regular files and directories, only portable relative paths.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sqlx::Connection;
use tar::{EntryType, Header};
use ytp_core::{Error, Result};

pub const DB_NAME: &str = "corpus.db";
pub const LEGACY_DB_NAME: &str = "michael_rosen.db";
const DIR_MEMBERS: &[&str] = &["downloads", "transcripts", "voice"];
const FILE_MEMBERS: &[&str] = &[DB_NAME, LEGACY_DB_NAME, "pronunciations.csv"];
const EXCLUDE_DIRS: &[&str] = &["output", "__pycache__", ".venv", "venv", ".voice_train"];
const EXCLUDE_SUFFIXES: &[&str] = &[".db-wal", ".db-shm", ".tmp"];

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_unpacked_bytes: u64,
    pub max_members: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_unpacked_bytes: 8 << 30,
            max_members: 100_000,
        }
    }
}

fn bad(msg: impl Into<String>) -> Error {
    Error::invalid(msg)
}

fn is_reserved(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

/// Check one member path; returns its components.
pub fn check_path(raw: &str, is_dir: bool, size: u64) -> Result<Vec<String>> {
    let mut name = raw.trim_end_matches('/');
    while let Some(rest) = name.strip_prefix("./") {
        name = rest;
    }
    if name.is_empty() || name == "." {
        return Ok(Vec::new()); // the archive root itself
    }
    let parts: Vec<&str> = name.split('/').collect();
    let unsafe_path = name.contains('\\')
        || name.contains('\0')
        || parts.iter().any(|p| {
            p.is_empty()
                || *p == "."
                || *p == ".."
                || p.contains(':')
                || p.ends_with('.')
                || p.ends_with(' ')
                || p.chars().any(|c| c.is_control())
        });
    if unsafe_path {
        return Err(bad("bundle contains a nonportable or unsafe path"));
    }
    if parts.iter().any(|p| is_reserved(p)) {
        return Err(bad("bundle contains a reserved device filename"));
    }
    let top = parts[0];
    let is_dir_member = DIR_MEMBERS.contains(&top);
    if !is_dir_member && !FILE_MEMBERS.contains(&top) {
        return Err(bad(format!("unexpected bundle member `{top}`")));
    }
    if !is_dir_member && (parts.len() != 1 || is_dir) {
        return Err(bad("bundle files must have the expected corpus layout"));
    }
    if top == "voice" {
        let ok = if is_dir {
            parts == ["voice"] || parts == ["voice", "refs"]
        } else if parts == ["voice", "voice.json"] {
            size <= 1 << 20
        } else if parts == ["voice", "adapter.safetensors"] {
            size <= 256 << 20
        } else {
            parts.len() == 3
                && parts[1] == "refs"
                && parts[2].to_ascii_lowercase().ends_with(".wav")
                && size <= 16 << 20
        };
        if !ok {
            return Err(bad(format!("unexpected or oversized voice entry `{name}`")));
        }
    }
    Ok(parts.into_iter().map(String::from).collect())
}

/// Extract `bundle` into the (empty, existing) directory `dest`.
pub fn extract(bundle: &Path, dest: &Path, limits: Limits) -> Result<()> {
    let file = File::open(bundle)?;
    let decoder = zstd::Decoder::new(file).map_err(|e| bad(format!("not a zstd stream: {e}")))?;
    extract_from(decoder, dest, limits)
}

pub fn extract_from<R: Read>(reader: R, dest: &Path, limits: Limits) -> Result<()> {
    let unreadable = |e: io::Error| bad(format!("could not read bundle: {e}"));
    let mut archive = tar::Archive::new(reader);
    let mut seen = HashSet::new();
    let mut members = 0usize;
    let mut total = 0u64;

    for entry in archive.entries().map_err(unreadable)? {
        let mut entry = entry.map_err(unreadable)?;
        let kind = entry.header().entry_type();
        let is_dir = match kind {
            EntryType::Regular => false,
            EntryType::Directory => true,
            // PAX global headers carry metadata only.
            EntryType::XGlobalHeader => continue,
            _ => return Err(bad("bundle links and special files are not supported")),
        };
        members += 1;
        if members > limits.max_members {
            return Err(bad("bundle has too many members"));
        }
        let raw = String::from_utf8(entry.path_bytes().into_owned())
            .map_err(|_| bad("bundle contains a non-UTF-8 path"))?;
        let size = entry.header().size().map_err(unreadable)?;
        let parts = check_path(&raw, is_dir, size)?;
        if parts.is_empty() {
            continue;
        }
        if !seen.insert(parts.join("/").to_lowercase()) {
            return Err(bad("bundle contains a duplicate member path"));
        }
        let target = parts.iter().fold(dest.to_path_buf(), |p, c| p.join(c));
        if is_dir {
            fs::create_dir_all(&target)?;
            continue;
        }
        total = total.saturating_add(size);
        if total > limits.max_unpacked_bytes {
            return Err(bad("bundle exceeds the maximum unpacked size"));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        // create_new: never follow or overwrite anything already there.
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        let copied = io::copy(&mut (&mut entry).take(size), &mut out).map_err(unreadable)?;
        if copied != size {
            return Err(bad("bundle is truncated"));
        }
    }
    // Old bundles name the database after one speaker; this app reads one name.
    let legacy = dest.join(LEGACY_DB_NAME);
    if legacy.exists() {
        if dest.join(DB_NAME).exists() {
            fs::remove_file(&legacy)?;
        } else {
            fs::rename(&legacy, dest.join(DB_NAME))?;
        }
    }
    Ok(())
}

struct TempGuard(Option<PathBuf>);

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}

fn is_sqlite_file(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 16];
    f.read_exact(&mut magic).is_ok() && &magic == b"SQLite format 3\0"
}

fn snapshot_database(db: &Path) -> Result<(PathBuf, Option<TempGuard>)> {
    if !is_sqlite_file(db) {
        return Ok((db.to_path_buf(), None));
    }
    let snap = std::env::temp_dir().join(format!("ytp-pack-{}.db", crate::random_suffix()));
    let guard = TempGuard(Some(snap.clone()));
    let db_owned = db.to_path_buf();
    let snap_str = snap.to_string_lossy().into_owned();

    let res = std::thread::spawn(move || -> Result<()> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(Error::internal)?;
        rt.block_on(async move {
            let mut src = match crate::open_rw(&db_owned).await {
                Ok(c) => c,
                Err(_) => crate::open_ro(&db_owned).await?,
            };
            let vac = sqlx::query("VACUUM INTO ?")
                .bind(&snap_str)
                .execute(&mut src)
                .await;
            let _ = src.close().await;
            vac?;
            let mut dst = crate::open_rw(Path::new(&snap_str)).await?;
            let _ = sqlx::query("PRAGMA journal_mode=DELETE")
                .execute(&mut dst)
                .await;
            let _ = dst.close().await;
            Ok(())
        })
    })
    .join()
    .map_err(|_| Error::internal("database snapshot thread panicked"))?;
    res?;
    Ok((snap, Some(guard)))
}

fn should_exclude_name(name: &str) -> bool {
    EXCLUDE_DIRS.contains(&name) || EXCLUDE_SUFFIXES.iter().any(|s| name.ends_with(s))
}

fn mtime_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn append_regular<W: io::Write>(
    tar: &mut tar::Builder<W>,
    arc_path: &str,
    src_path: &Path,
) -> Result<()> {
    let meta = fs::metadata(src_path)?;
    let size = meta.len();
    check_path(arc_path, false, size)?;
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::Regular);
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(mtime_secs(&meta));
    header.set_size(size);
    header.set_cksum();
    let mut file = File::open(src_path)?;
    tar.append_data(&mut header, arc_path, &mut file)?;
    Ok(())
}

fn append_dir_recursive<W: io::Write>(
    tar: &mut tar::Builder<W>,
    arc_prefix: &str,
    dir_path: &Path,
) -> Result<()> {
    let meta = fs::metadata(dir_path)?;
    check_path(arc_prefix, true, 0)?;
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::Directory);
    header.set_mode(0o755);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(mtime_secs(&meta));
    header.set_size(0);
    header.set_cksum();
    tar.append_data(&mut header, format!("{arc_prefix}/"), io::empty())?;

    let mut entries: Vec<_> = fs::read_dir(dir_path)?
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let fname = entry.file_name();
        let name = fname.to_string_lossy();
        if should_exclude_name(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(lmeta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if lmeta.file_type().is_symlink() {
            continue;
        }
        let child_arc = format!("{arc_prefix}/{name}");
        if lmeta.is_dir() {
            if check_path(&child_arc, true, 0).is_ok() {
                append_dir_recursive(tar, &child_arc, &path)?;
            }
        } else if lmeta.is_file() && check_path(&child_arc, false, lmeta.len()).is_ok() {
            append_regular(tar, &child_arc, &path)?;
        }
    }
    Ok(())
}

/// Pack `corpus_dir` (`corpus.db`, `downloads/`, `transcripts/`,
/// `pronunciations.csv`, `voice/`) into a `.tar.zst` bundle at `out_path`.
///
/// Mirrors `scripts/corpus.py::pack_bundle`: excludes `.db-wal`/`.db-shm`/`.tmp`
/// and scratch directories, takes a WAL-safe SQLite snapshot when packing a
/// database, and writes the bundle atomically.
pub fn pack_corpus(corpus_dir: &Path, out_path: &Path) -> Result<()> {
    if !corpus_dir.is_dir() {
        return Err(Error::not_found("corpus directory does not exist"));
    }
    let db_path = [DB_NAME, LEGACY_DB_NAME]
        .iter()
        .map(|name| corpus_dir.join(name))
        .find(|p| p.is_file());

    let downloads = corpus_dir.join("downloads");
    let transcripts = corpus_dir.join("transcripts");
    let pronunciations = corpus_dir.join("pronunciations.csv");
    let voice = corpus_dir.join("voice");

    let has_any = db_path.is_some()
        || downloads.is_dir()
        || transcripts.is_dir()
        || pronunciations.is_file()
        || voice.is_dir();
    if !has_any {
        return Err(Error::not_found(
            "nothing to pack: corpus directory has no database or media members",
        ));
    }

    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp_name = format!(
        ".{}.tmp.{}",
        out_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("bundle"),
        crate::random_suffix()
    );
    let tmp_path = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(tmp_name);
    let mut tmp_guard = TempGuard(Some(tmp_path.clone()));

    let (_snap_guard, db_snap) = match db_path {
        Some(ref p) => {
            let (snap, g) = snapshot_database(p)?;
            (g, Some(snap))
        }
        None => (None, None),
    };

    {
        let out_file = File::create(&tmp_path)?;
        let encoder = zstd::Encoder::new(out_file, 3).map_err(Error::internal)?;
        let mut tar = tar::Builder::new(encoder);

        if let Some(ref db) = db_snap {
            append_regular(&mut tar, DB_NAME, db)?;
        }
        if downloads.is_dir() {
            append_dir_recursive(&mut tar, "downloads", &downloads)?;
        }
        if transcripts.is_dir() {
            append_dir_recursive(&mut tar, "transcripts", &transcripts)?;
        }
        if pronunciations.is_file() {
            append_regular(&mut tar, "pronunciations.csv", &pronunciations)?;
        }
        if voice.is_dir() {
            append_dir_recursive(&mut tar, "voice", &voice)?;
        }

        let encoder = tar.into_inner()?;
        encoder.finish()?;
    }

    fs::rename(&tmp_path, out_path)?;
    tmp_guard.0 = None;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_rules() {
        assert_eq!(
            check_path("corpus.db", false, 1).unwrap(),
            vec!["corpus.db"]
        );
        assert!(check_path("./corpus.db", false, 1).is_ok());
        assert!(check_path("downloads/a/b.mp4", false, 1).is_ok());
        assert!(check_path("downloads/", true, 0).is_ok());
        for evil in [
            "../x",
            "/etc/passwd",
            "downloads/../../x",
            "downloads\\x",
            "C:/x",
            "downloads/a:b",
            "downloads/x.",
            "downloads/NUL.txt",
            "downloads//x",
            "evil.txt",
            "corpus.db/x",
        ] {
            assert!(check_path(evil, false, 1).is_err(), "{evil}");
        }
        assert!(check_path("corpus.db", true, 0).is_err());
        assert!(check_path("voice/refs/a.wav", false, 10).is_ok());
        assert!(check_path("voice/refs/a.mp3", false, 10).is_err());
        assert!(check_path("voice/other", true, 0).is_err());
        assert!(check_path("voice/voice.json", false, 2 << 20).is_err());
    }

    #[tokio::test]
    async fn pack_corpus_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let corpus = dir.path().join("corpus");
        fs::create_dir_all(corpus.join("downloads")).unwrap();
        fs::create_dir_all(corpus.join("downloads").join("__pycache__")).unwrap();
        fs::create_dir_all(corpus.join("voice").join("refs")).unwrap();

        let db = corpus.join(DB_NAME);
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&db)
            .create_if_missing(true);
        let mut conn = sqlx::ConnectOptions::connect(&opts).await.unwrap();
        sqlx::query("PRAGMA journal_mode=WAL")
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE sources (id INTEGER PRIMARY KEY, video_id TEXT NOT NULL, source_file TEXT NOT NULL)")
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE word_clips (id INTEGER PRIMARY KEY, source_id INTEGER NOT NULL, word TEXT NOT NULL, start_time REAL NOT NULL, end_time REAL NOT NULL, source_file TEXT NOT NULL)")
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::query("INSERT INTO sources VALUES (1, 'v1', 'downloads/v1.mp4')")
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::query("INSERT INTO word_clips VALUES (1, 1, 'hello', 0.1, 0.4, 'downloads/v1.mp4')")
            .execute(&mut conn)
            .await
            .unwrap();
        // Keep WAL active without closing before snapshot.
        fs::write(corpus.join("downloads").join("v1.mp4"), b"video").unwrap();
        fs::write(corpus.join("downloads").join("ignored.tmp"), b"tmp").unwrap();
        fs::write(corpus.join("downloads").join("__pycache__").join("x.pyc"), b"pyc").unwrap();
        fs::write(corpus.join("pronunciations.csv"), b"nug,N AH G\n").unwrap();
        fs::write(corpus.join("voice").join("voice.json"), b"{\"name\":\"test\"}").unwrap();
        fs::write(corpus.join("voice").join("refs").join("ref1.wav"), b"RIFF").unwrap();

        let out_bundle = dir.path().join("packed.tar.zst");
        pack_corpus(&corpus, &out_bundle).unwrap();
        let _ = conn.close().await;

        let extracted = dir.path().join("extracted");
        fs::create_dir_all(&extracted).unwrap();
        extract(&out_bundle, &extracted, Limits::default()).unwrap();

        assert!(extracted.join("corpus.db").is_file());
        assert_eq!(fs::read(extracted.join("downloads").join("v1.mp4")).unwrap(), b"video");
        assert!(!extracted.join("downloads").join("ignored.tmp").exists());
        assert!(!extracted.join("downloads").join("__pycache__").exists());
        assert_eq!(fs::read(extracted.join("pronunciations.csv")).unwrap(), b"nug,N AH G\n");
        assert_eq!(fs::read(extracted.join("voice").join("refs").join("ref1.wav")).unwrap(), b"RIFF");
        crate::validate_db(&extracted.join("corpus.db")).await.unwrap();
    }
}
