use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use rayon::prelude::*;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use walkdir::WalkDir;

use crate::bridge::BridgeWorker;
use crate::db::{self, strip_path, thumb_path, QUALITY_VERSION, VIDEO_VERSION};
use crate::model::FileRow;

const QHASH_CHUNK: u64 = 1 << 20; // 1 MB
const THUMB_PX: i64 = 480;

pub fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext,
        ".nef" | ".nrw" | ".jpg" | ".jpeg" | ".heic" | ".heif" | ".png" | ".tif" | ".tiff"
    )
}

pub fn is_video_ext(ext: &str) -> bool {
    matches!(ext, ".mov" | ".mp4" | ".m4v" | ".avi")
}

pub fn find_media(root: &str) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    let walker = WalkDir::new(root).into_iter().filter_entry(|e| {
        if e.depth() == 0 {
            return true;
        }
        let name = e.file_name().to_string_lossy();
        !name.starts_with('.')
    });
    for entry in walker.flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let ext = entry
            .path()
            .extension()
            .map(|x| format!(".{}", x.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        if is_image_ext(&ext) {
            out.push((entry.path().to_string_lossy().to_string(), "image"));
        } else if is_video_ext(&ext) {
            out.push((entry.path().to_string_lossy().to_string(), "video"));
        }
    }
    out
}

pub fn quick_hash(path: &str, size: u64) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let mut h = Sha1::new();
    h.update(size.to_string().as_bytes());
    let mut buf = vec![0u8; QHASH_CHUNK as usize];
    if size <= 4 * QHASH_CHUNK {
        loop {
            let n = f.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
    } else {
        for pos in [0, size / 2, size - QHASH_CHUNK] {
            f.seek(SeekFrom::Start(pos)).ok()?;
            let n = f.read(&mut buf).ok()?;
            h.update(&buf[..n]);
        }
    }
    Some(hex::encode(h.finalize()))
}

pub fn fill_qhashes(rows: &mut [FileRow], cache: &Path) {
    let mut by_size: HashMap<i64, Vec<usize>> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        by_size.entry(r.size).or_default().push(i);
    }
    let todo: Vec<(usize, String, u64)> = by_size
        .into_values()
        .filter(|idxs| idxs.len() >= 2)
        .flatten()
        .filter(|&i| rows[i].qhash.is_none())
        .map(|i| (i, rows[i].path.clone(), rows[i].size.max(0) as u64))
        .collect();
    if todo.is_empty() {
        return;
    }
    let computed: Vec<(usize, String, String)> = todo
        .into_par_iter()
        .filter_map(|(i, p, sz)| quick_hash(&p, sz).map(|q| (i, p, q)))
        .collect();
    let mut db_updates = Vec::with_capacity(computed.len());
    for (i, p, q) in computed {
        rows[i].qhash = Some(q.clone());
        db_updates.push((p, q));
    }
    if let Ok(mut conn) = db::open_db(cache) {
        let _ = db::update_qhashes(&mut conn, &db_updates);
    }
}

pub fn has_quality(row: &FileRow) -> bool {
    row.quality
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.get("v").and_then(|x| x.as_i64()))
        == Some(QUALITY_VERSION)
}

pub fn has_video_meta(row: &FileRow, cache: &Path) -> bool {
    let Some(meta) = row
        .video_meta
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
    else {
        return false;
    };
    if meta.get("v").and_then(|x| x.as_i64()) != Some(VIDEO_VERSION) {
        return false;
    }
    let strip_n = meta.get("strip_n").and_then(|x| x.as_i64()).unwrap_or(0);
    if strip_n > 0 && !strip_path(cache, &row.path).exists() {
        return false;
    }
    true
}

fn file_stat(path: &str) -> Option<(i64, f64)> {
    let md = fs::metadata(path).ok()?;
    let mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    Some((md.len() as i64, mtime))
}

/// Phase 1: Ultra-fast parallel ingest (cached SQLite reuse + single-pass Swift ImageIO/AVAsset workers).
/// Transitions to UI-ready without blocking on Vision ML scoring or deep video analysis.
pub fn fast_scan<F>(
    root: &str,
    cache: &Path,
    rescan: bool,
    progress: F,
) -> Result<Vec<FileRow>, String>
where
    F: Fn(usize, usize, &str) + Send + Sync + 'static,
{
    let mut conn = db::open_db(cache).map_err(|e| format!("DB open failed: {}", e))?;
    let cached = if rescan {
        HashMap::new()
    } else {
        db::load_all(&conn).unwrap_or_default()
    };

    progress(0, 0, "Scanning folder");
    let found = find_media(root);
    let mut seen: HashSet<String> = HashSet::with_capacity(found.len());
    let mut rows: Vec<FileRow> = Vec::with_capacity(found.len());
    let mut todo: Vec<(String, &'static str, i64, f64)> = Vec::new();

    for (path, kind) in found {
        let Some((size, mtime)) = file_stat(&path) else {
            continue;
        };
        seen.insert(path.clone());
        if let Some(old) = cached.get(&path) {
            let fresh = old.size == size && (old.mtime - mtime).abs() < 1.0;
            if fresh {
                let thumb_ok = match &old.thumb {
                    None => true,
                    Some(t) => Path::new(t).exists(),
                };
                if thumb_ok {
                    if kind == "video" {
                        rows.push(old.clone());
                        continue;
                    }
                    let has_fp = old.dhash.as_ref().map(|d| d.len() == 64).unwrap_or(false)
                        && old.color.is_some();
                    if old.thumb.is_none() || has_fp {
                        rows.push(old.clone());
                        continue;
                    }
                }
            }
        }
        todo.push((path, kind, size, mtime));
    }

    let vanished: Vec<String> = cached
        .keys()
        .filter(|p| !seen.contains(*p))
        .cloned()
        .collect();
    db::forget(&mut conn, &vanished, false);

    let total = todo.len();
    if total > 0 {
        progress(0, total, "Preparing native media engine");
        let n_workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 8)
            .min(total);
        // Ensure bridge is compiled once before spawning parallel workers
        let _ = crate::bridge::bridge_binary();
        progress(0, total, "Reading new files");

        let queue = Arc::new(Mutex::new(todo.into_iter()));
        let results = Arc::new(Mutex::new(Vec::<FileRow>::with_capacity(total)));
        let done = Arc::new(AtomicUsize::new(0));
        let progress = Arc::new(progress);
        let cache_pb = cache.to_path_buf();

        let mut handles = Vec::with_capacity(n_workers);
        for _ in 0..n_workers {
            let q = Arc::clone(&queue);
            let res = Arc::clone(&results);
            let done_c = Arc::clone(&done);
            let prog = Arc::clone(&progress);
            let cdir = cache_pb.clone();
            handles.push(std::thread::spawn(move || {
                let mut worker = BridgeWorker::spawn();
                loop {
                    let job = {
                        let mut guard = q.lock().unwrap();
                        guard.next()
                    };
                    let Some((path, kind, size, mtime)) = job else {
                        break;
                    };
                    let tpath = thumb_path(&cdir, &path);
                    let tstr = tpath.to_string_lossy().to_string();
                    let row = if let Some(w) = worker.as_mut() {
                        let req = if kind == "image" {
                            json!({"op": "photo", "path": path, "thumb": tstr, "max_px": THUMB_PX})
                        } else {
                            json!({"op": "video_fast", "path": path, "thumb": tstr, "max_px": THUMB_PX})
                        };
                        let resp = w.call(&req);
                        if resp.is_none() {
                            worker = BridgeWorker::spawn();
                        }
                        if let Some(v) = resp {
                            let ok = v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
                            let thumb_ok = v.get("thumb").and_then(|x| x.as_bool()).unwrap_or(false);
                            let taken = v.get("taken").and_then(|x| x.as_f64()).unwrap_or(mtime);
                            let w_px = v.get("w").and_then(|x| x.as_i64());
                            let h_px = v.get("h").and_then(|x| x.as_i64());
                            let dhash = v.get("dhash").and_then(|x| x.as_str()).map(String::from);
                            let color = v.get("color").and_then(|x| x.as_str()).map(String::from);
                            FileRow {
                                path,
                                size,
                                mtime,
                                taken,
                                w: w_px,
                                h: h_px,
                                dhash: if ok { dhash } else { None },
                                qhash: None,
                                thumb: if ok && thumb_ok { Some(tstr) } else { None },
                                kind: kind.to_string(),
                                color: if ok { color } else { None },
                                quality: None,
                                video_meta: None,
                            }
                        } else {
                            FileRow {
                                path,
                                size,
                                mtime,
                                taken: mtime,
                                w: None,
                                h: None,
                                dhash: None,
                                qhash: None,
                                thumb: None,
                                kind: kind.to_string(),
                                color: None,
                                quality: None,
                                video_meta: None,
                            }
                        }
                    } else {
                        FileRow {
                            path,
                            size,
                            mtime,
                            taken: mtime,
                            w: None,
                            h: None,
                            dhash: None,
                            qhash: None,
                            thumb: None,
                            kind: kind.to_string(),
                            color: None,
                            quality: None,
                            video_meta: None,
                        }
                    };
                    res.lock().unwrap().push(row);
                    let d = done_c.fetch_add(1, Ordering::Relaxed) + 1;
                    prog(d, total, "Reading new files");
                }
            }));
        }
        for h in handles {
            let _ = h.join();
        }
        let new_rows = Arc::try_unwrap(results).unwrap().into_inner().unwrap();
        let _ = db::save_rows_batch(&mut conn, &new_rows);
        rows.extend(new_rows);
    }

    fill_qhashes(&mut rows, cache);
    Ok(rows)
}

pub fn analyze_one_video(row: &FileRow, cache: &Path) -> Option<FileRow> {
    let mut worker = BridgeWorker::spawn()?;
    let spath = strip_path(cache, &row.path).to_string_lossy().to_string();
    let tpath = thumb_path(cache, &row.path).to_string_lossy().to_string();
    let resp = worker.call(&json!({
        "op": "video_analyze",
        "path": row.path,
        "strip": spath,
        "thumb": tpath,
    }))?;
    if resp.get("error").is_some() {
        return None;
    }
    let mut updated = row.clone();
    if let Some(w) = resp.get("w").and_then(|v| v.as_i64()) {
        updated.w = Some(w);
    }
    if let Some(h) = resp.get("h").and_then(|v| v.as_i64()) {
        updated.h = Some(h);
    }
    if let Some(t) = resp.get("taken").and_then(|v| v.as_f64()) {
        updated.taken = t;
    }
    if updated.thumb.is_none() && Path::new(&tpath).exists() {
        updated.thumb = Some(tpath);
    }
    updated.video_meta = Some(resp.to_string());
    if let Ok(conn) = db::open_db(cache) {
        let _ = db::save_row(&conn, &updated);
    }
    Some(updated)
}

pub fn reprocess_video(path: &str, cache: &Path) -> Option<FileRow> {
    let (size, mtime) = file_stat(path)?;
    let tpath = thumb_path(cache, path).to_string_lossy().to_string();
    let _ = fs::remove_file(&tpath);
    let spath = strip_path(cache, path).to_string_lossy().to_string();
    let _ = fs::remove_file(&spath);
    let mut worker = BridgeWorker::spawn()?;
    let fast = worker.call(&json!({
        "op": "video_fast", "path": path, "thumb": tpath, "max_px": THUMB_PX
    }));
    let thumb_ok = fast
        .as_ref()
        .and_then(|v| v.get("thumb"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut row = FileRow {
        path: path.to_string(),
        size,
        mtime,
        taken: fast
            .as_ref()
            .and_then(|v| v.get("taken"))
            .and_then(|v| v.as_f64())
            .unwrap_or(mtime),
        w: fast.as_ref().and_then(|v| v.get("w")).and_then(|v| v.as_i64()),
        h: fast.as_ref().and_then(|v| v.get("h")).and_then(|v| v.as_i64()),
        dhash: None,
        qhash: None,
        thumb: if thumb_ok { Some(tpath.clone()) } else { None },
        kind: "video".to_string(),
        color: None,
        quality: None,
        video_meta: None,
    };
    if let Some(resp) = worker.call(&json!({
        "op": "video_analyze", "path": path, "strip": spath, "thumb": tpath
    })) {
        if resp.get("error").is_none() {
            row.video_meta = Some(resp.to_string());
            if row.thumb.is_none() && Path::new(&tpath).exists() {
                row.thumb = Some(tpath);
            }
        }
    }
    if let Ok(conn) = db::open_db(cache) {
        let _ = db::save_row(&conn, &row);
    }
    Some(row)
}
