use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::{params, Connection};
use sha1::{Digest, Sha1};

use crate::model::FileRow;

pub const QUALITY_VERSION: i64 = 1;
pub const VIDEO_VERSION: i64 = 1;
pub const PREVIEW_CACHE_BYTES: u64 = 500 * 1024 * 1024;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files (
    path  TEXT PRIMARY KEY,
    size  INTEGER NOT NULL,
    mtime REAL NOT NULL,
    taken REAL NOT NULL,
    w     INTEGER,
    h     INTEGER,
    dhash TEXT,
    qhash TEXT,
    thumb TEXT,
    kind  TEXT NOT NULL,
    color TEXT,
    quality TEXT,
    video_meta TEXT
)";

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn sha1_hex(s: &str) -> String {
    let mut h = Sha1::new();
    h.update(s.as_bytes());
    hex::encode(h.finalize())
}

pub fn cache_root() -> PathBuf {
    home_dir().join("Library").join("Caches").join("photocull")
}

pub fn cache_dir(root: &str) -> PathBuf {
    let key = &sha1_hex(root)[..12];
    let d = cache_root().join(key);
    let _ = fs::create_dir_all(d.join("thumbs"));
    let _ = fs::create_dir_all(d.join("previews"));
    let _ = fs::create_dir_all(d.join("strips"));
    d
}

pub fn thumb_path(cache: &Path, path: &str) -> PathBuf {
    cache.join("thumbs").join(format!("{}.jpg", sha1_hex(path)))
}

pub fn strip_path(cache: &Path, path: &str) -> PathBuf {
    cache.join("strips").join(format!("{}.jpg", sha1_hex(path)))
}

pub fn open_db(cache: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(cache.join("index.db"))?;
    let _ = conn.pragma_update(None, "journal_mode", "WAL");
    let _ = conn.pragma_update(None, "synchronous", "NORMAL");
    conn.execute_batch(SCHEMA)?;
    let cols: HashSet<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(files)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        rows.filter_map(Result::ok).collect()
    };
    for col in ["color", "quality", "video_meta"] {
        if !cols.contains(col) {
            let _ = conn.execute(&format!("ALTER TABLE files ADD COLUMN {} TEXT", col), []);
        }
    }
    Ok(conn)
}

pub fn load_all(conn: &Connection) -> rusqlite::Result<HashMap<String, FileRow>> {
    let mut stmt = conn.prepare(
        "SELECT path, size, mtime, taken, w, h, dhash, qhash, thumb, kind, color, quality, video_meta FROM files",
    )?;
    let mut out = HashMap::new();
    let iter = stmt.query_map([], |r| {
        Ok(FileRow {
            path: r.get(0)?,
            size: r.get(1)?,
            mtime: r.get(2)?,
            taken: r.get(3)?,
            w: r.get(4)?,
            h: r.get(5)?,
            dhash: r.get(6)?,
            qhash: r.get(7)?,
            thumb: r.get(8)?,
            kind: r.get(9)?,
            color: r.get(10)?,
            quality: r.get(11)?,
            video_meta: r.get(12)?,
        })
    })?;
    for row in iter.flatten() {
        out.insert(row.path.clone(), row);
    }
    Ok(out)
}

pub fn save_row(conn: &Connection, r: &FileRow) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO files (path, size, mtime, taken, w, h, dhash, qhash, thumb, kind, color, quality, video_meta)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            r.path, r.size, r.mtime, r.taken, r.w, r.h, r.dhash, r.qhash, r.thumb, r.kind,
            r.color, r.quality, r.video_meta
        ],
    )?;
    Ok(())
}

pub fn save_rows_batch(conn: &mut Connection, rows: &[FileRow]) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare_cached(
            "INSERT OR REPLACE INTO files (path, size, mtime, taken, w, h, dhash, qhash, thumb, kind, color, quality, video_meta)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        )?;
        for r in rows {
            stmt.execute(params![
                r.path, r.size, r.mtime, r.taken, r.w, r.h, r.dhash, r.qhash, r.thumb, r.kind,
                r.color, r.quality, r.video_meta
            ])?;
        }
    }
    tx.commit()
}

pub fn update_qhashes(conn: &mut Connection, updates: &[(String, String)]) -> rusqlite::Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare_cached("UPDATE files SET qhash=?1 WHERE path=?2")?;
        for (p, q) in updates {
            stmt.execute(params![q, p])?;
        }
    }
    tx.commit()
}

pub fn update_quality(conn: &mut Connection, updates: &[(String, String)]) -> rusqlite::Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare_cached("UPDATE files SET quality=?1 WHERE path=?2")?;
        for (p, q) in updates {
            stmt.execute(params![q, p])?;
        }
    }
    tx.commit()
}

pub fn forget(conn: &mut Connection, paths: &[String], keep_thumbs: bool) {
    if paths.is_empty() {
        return;
    }
    if !keep_thumbs {
        if let Ok(mut stmt) = conn.prepare("SELECT thumb FROM files WHERE path=?1") {
            for p in paths {
                if let Ok(Some(t)) = stmt.query_row([p], |r| r.get::<_, Option<String>>(0)) {
                    let _ = fs::remove_file(t);
                }
            }
        }
    }
    if let Ok(tx) = conn.transaction() {
        if let Ok(mut stmt) = tx.prepare_cached("DELETE FROM files WHERE path=?1") {
            for p in paths {
                let _ = stmt.execute([p]);
            }
        }
        let _ = tx.commit();
    }
}

pub fn recent_folders() -> Vec<String> {
    let p = cache_root().join("recent.json");
    fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|d| Path::new(d).is_dir())
        .collect()
}

pub fn remember_folder(path: &str) {
    let mut paths: Vec<String> = vec![path.to_string()];
    for p in recent_folders() {
        if p != path {
            paths.push(p);
        }
    }
    paths.truncate(6);
    let file = cache_root().join("recent.json");
    if let Some(parent) = file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(&paths) {
        let _ = fs::write(file, json);
    }
}

pub fn prune_previews(cache: &Path, keep_ids: Option<&HashSet<String>>, limit: u64) {
    let folder = cache.join("previews");
    let Ok(rd) = fs::read_dir(&folder) else { return };
    let mut entries = Vec::new();
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("jpg") {
            continue;
        }
        if let Some(keep) = keep_ids {
            if let Some(stem) = path.file_stem().and_then(|x| x.to_str()) {
                if !keep.contains(stem) {
                    let _ = fs::remove_file(&path);
                    continue;
                }
            }
        }
        if let Ok(meta) = e.metadata() {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            entries.push((mtime, meta.len(), path));
        }
    }
    let mut total: u64 = entries.iter().map(|e| e.1).sum();
    entries.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (_, sz, path) in entries {
        if total <= limit {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(sz);
        }
    }
}

pub fn prune_thumbs(cache: &Path, keep: &HashSet<String>) {
    let Ok(rd) = fs::read_dir(cache.join("thumbs")) else { return };
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) == Some("jpg") {
            if !keep.contains(&path.to_string_lossy().to_string()) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

pub fn prune_strips(cache: &Path, video_paths: &HashSet<String>) {
    let keep: HashSet<String> = video_paths
        .iter()
        .map(|p| strip_path(cache, p).to_string_lossy().to_string())
        .collect();
    let Ok(rd) = fs::read_dir(cache.join("strips")) else { return };
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) == Some("jpg") {
            if !keep.contains(&path.to_string_lossy().to_string()) {
                let _ = fs::remove_file(path);
            }
        }
    }
}
