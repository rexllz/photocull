use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, Path as AxPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, Notify};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::bridge::{self, BridgeWorker};
use crate::db::{self, strip_path, PREVIEW_CACHE_BYTES};
use crate::grouping;
use crate::log;
use crate::model::{
    FileRow, Group, GroupDto, InboxFileDto, InboxItem, InboxItemDto, PayloadDto, Shot, ShotDto,
    StateDto,
};
use crate::scanner;

const PREVIEW_PX: i64 = 2400;
const MAX_ZIP_SHOTS: usize = 500;
const PHONE_POLL_MAX: u64 = 15;
const PHONE_CONNECTED_TTL: Duration = Duration::from_secs(25);
const MAX_INBOX: usize = 20;

const DENIED_HTML: &str = r#"<!doctype html><meta charset="utf-8"><title>photocull</title>
<body style="font:16px -apple-system,sans-serif;background:#0e1012;color:#eceef1;padding:60px;text-align:center">
<h2>This link is missing its key or has expired</h2>
<p style="color:#99a1ab">__HINT__</p>"#;

fn random_token() -> String {
    let mut buf = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

fn ct_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn relpath(path: &str, root: &str) -> String {
    let p = Path::new(path);
    let r = Path::new(root);
    if let Ok(rel) = p.strip_prefix(r) {
        let s = rel.to_string_lossy().to_string();
        if s.is_empty() { ".".to_string() } else { s }
    } else {
        path.to_string()
    }
}

struct TrashBatch {
    rows: Vec<FileRow>,
    landed: HashMap<String, Option<String>>,
}

struct TrimEntry {
    path: String,
    landed: HashMap<String, Option<String>>,
    old_row: FileRow,
}

pub struct Inner {
    pub token: String,
    pub port: u16,
    pub threshold: i32,
    pub window: i32,
    pub video_threshold: i32,
    pub video_window: i32,
    pub status: String, // idle | scanning | ready | error
    pub root: Option<String>,
    pub cache: Option<PathBuf>,
    pub error: Option<String>,
    pub done: usize,
    pub total: usize,
    pub phase: String,
    pub bg_done: usize,
    pub bg_total: usize,
    pub bg_phase: String,
    pub bg_ver: u64,
    pub scan_gen: u64,
    pub rows: Vec<FileRow>,
    pub groups: Vec<Group>,
    pub singles: Vec<Shot>,
    pub video_groups: Vec<Group>,
    pub video_singles: Vec<Shot>,
    pub videos: Vec<Shot>,
    pub shots: HashMap<String, Shot>,
    pub skipped: HashSet<String>,
    pub video_skipped: HashSet<String>,
    last_trash: Option<TrashBatch>,
    last_trim: Option<Vec<TrimEntry>>,
    pub new_previews: usize,
    // Phone access
    pub phone_token: Option<String>,
    pub phone_ip: Option<String>,
    pub phone_qr: Option<Vec<u8>>,
    pub phone_seen: Option<Instant>,
    pub phone_waiters: usize,
    pub phone_seq: u64,
    pub phone_inbox: Vec<InboxItem>,
    pub phone_sent: HashSet<String>,
    pub phone_shutdown: Option<oneshot::Sender<()>>,
}

pub struct AppState {
    pub inner: Mutex<Inner>,
    pub inbox_notify: Notify,
    pub shutdown_notify: Notify,
}

impl AppState {
    pub fn new(port: u16) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner {
                token: random_token(),
                port,
                threshold: 10,
                window: 30,
                video_threshold: 10,
                video_window: 120,
                status: "idle".into(),
                root: None,
                cache: None,
                error: None,
                done: 0,
                total: 0,
                phase: String::new(),
                bg_done: 0,
                bg_total: 0,
                bg_phase: String::new(),
                bg_ver: 0,
                scan_gen: 0,
                rows: Vec::new(),
                groups: Vec::new(),
                singles: Vec::new(),
                video_groups: Vec::new(),
                video_singles: Vec::new(),
                videos: Vec::new(),
                shots: HashMap::new(),
                skipped: HashSet::new(),
                video_skipped: HashSet::new(),
                last_trash: None,
                last_trim: None,
                new_previews: 0,
                phone_token: None,
                phone_ip: None,
                phone_qr: None,
                phone_seen: None,
                phone_waiters: 0,
                phone_seq: 0,
                phone_inbox: Vec::new(),
                phone_sent: HashSet::new(),
                phone_shutdown: None,
            }),
            inbox_notify: Notify::new(),
            shutdown_notify: Notify::new(),
        })
    }

    pub fn token(&self) -> String {
        self.inner.lock().unwrap().token.clone()
    }

    pub fn open_folder(self: &Arc<Self>, folder: &str, rescan: bool) -> Option<String> {
        let expanded = if let Some(rest) = folder.strip_prefix("~/") {
            db::home_dir().join(rest)
        } else if folder == "~" {
            db::home_dir()
        } else {
            PathBuf::from(folder)
        };
        if folder.is_empty() || !expanded.is_dir() {
            return Some("That folder doesn't exist.".into());
        }
        let resolved = fs::canonicalize(&expanded)
            .unwrap_or(expanded)
            .to_string_lossy()
            .to_string();

        let gen = {
            let mut g = self.inner.lock().unwrap();
            if g.status == "scanning" {
                return Some("A scan is already running.".into());
            }
            if g.root.as_deref() != Some(resolved.as_str()) {
                g.skipped.clear();
                g.video_skipped.clear();
                g.phone_inbox.clear();
                g.phone_sent.clear();
                self.inbox_notify.notify_waiters();
            }
            g.scan_gen += 1;
            let gen = g.scan_gen;
            g.status = "scanning".into();
            g.root = Some(resolved.clone());
            g.error = None;
            g.last_trash = None;
            g.last_trim = None;
            g.done = 0;
            g.total = 0;
            g.phase = "Scanning folder".into();
            g.bg_done = 0;
            g.bg_total = 0;
            g.bg_phase.clear();
            g.rows.clear();
            g.groups.clear();
            g.singles.clear();
            g.video_groups.clear();
            g.video_singles.clear();
            g.videos.clear();
            g.shots.clear();
            gen
        };

        let app = Arc::clone(self);
        std::thread::spawn(move || {
            let started = Instant::now();
            log::event("SCAN", log::BLUE, &format!("Opening {}", log::short_path(Path::new(&resolved))));
            let cache = db::cache_dir(&resolved);
            let app_prog = Arc::clone(&app);
            let res = scanner::fast_scan(&resolved, &cache, rescan, move |done, total, phase| {
                let mut g = app_prog.inner.lock().unwrap();
                if g.scan_gen == gen {
                    g.done = done;
                    g.total = total;
                    g.phase = phase.to_string();
                }
            });
            match res {
                Ok(rows) => {
                    let keep_ids: HashSet<String>;
                    let keep_thumbs: HashSet<String>;
                    let keep_vids: HashSet<String>;
                    let (n_photos, n_videos, n_pgroups, n_vgroups);
                    {
                        let mut g = app.inner.lock().unwrap();
                        if g.scan_gen != gen {
                            return;
                        }
                        g.cache = Some(cache.clone());
                        g.rows = rows;
                        g.regroup_locked();
                        g.status = "ready".into();
                        g.bg_ver += 1;
                        n_photos = g.shots.values().filter(|s| !s.video).count();
                        n_videos = g.videos.len();
                        n_pgroups = g.groups.len();
                        n_vgroups = g.video_groups.len();
                        keep_ids = g.shots.keys().cloned().collect();
                        keep_thumbs = g.rows.iter().filter_map(|r| r.thumb.clone()).collect();
                        keep_vids = g
                            .rows
                            .iter()
                            .filter(|r| r.kind == "video")
                            .map(|r| r.path.clone())
                            .collect();
                    }
                    log::event(
                        "SCAN",
                        log::GREEN,
                        &format!(
                            "Ready in {:.2}s — {} photos ({} groups), {} videos ({} groups)",
                            started.elapsed().as_secs_f64(),
                            n_photos,
                            n_pgroups,
                            n_videos,
                            n_vgroups
                        ),
                    );
                    db::prune_previews(&cache, Some(&keep_ids), PREVIEW_CACHE_BYTES);
                    db::prune_thumbs(&cache, &keep_thumbs);
                    db::prune_strips(&cache, &keep_vids);
                    db::remember_folder(&resolved);
                    // Launch Phase 2 non-blocking background analysis!
                    app.spawn_background_enrichment(gen, cache);
                }
                Err(msg) => {
                    log::event_err("SCAN", &format!("Failed: {}", msg));
                    let mut g = app.inner.lock().unwrap();
                    if g.scan_gen == gen {
                        g.status = "error".into();
                        g.error = Some(format!("Scan failed: {}", msg));
                    }
                }
            }
        });
        None
    }

    fn spawn_background_enrichment(self: &Arc<Self>, gen: u64, cache: PathBuf) {
        let app = Arc::clone(self);
        std::thread::spawn(move || {
            // Collect unscored videos and photos
            let (todo_videos, todo_photos): (Vec<FileRow>, Vec<FileRow>) = {
                let g = app.inner.lock().unwrap();
                if g.scan_gen != gen {
                    return;
                }
                let vids = g
                    .rows
                    .iter()
                    .filter(|r| r.kind == "video" && !scanner::has_video_meta(r, &cache))
                    .cloned()
                    .collect();
                let imgs = g
                    .rows
                    .iter()
                    .filter(|r| r.kind == "image" && !scanner::has_quality(r))
                    .cloned()
                    .collect();
                (vids, imgs)
            };

            // 1. Background video analysis (fast 10x Swift mediabridge across parallel workers)
            if !todo_videos.is_empty() {
                let total = todo_videos.len();
                let bg_t0 = Instant::now();
                log::event("BG", log::CYAN, &format!("Analyzing {} video(s) in background…", total));
                {
                    let mut g = app.inner.lock().unwrap();
                    if g.scan_gen != gen {
                        return;
                    }
                    g.bg_done = 0;
                    g.bg_total = total;
                    g.bg_phase = "Analyzing videos".into();
                }
                let n_workers = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .clamp(2, 6)
                    .min(total);
                let queue = Arc::new(Mutex::new(todo_videos.into_iter()));
                let done_cnt = Arc::new(AtomicUsize::new(0));
                let mut handles = Vec::with_capacity(n_workers);
                for _ in 0..n_workers {
                    let q = Arc::clone(&queue);
                    let app_w = Arc::clone(&app);
                    let done_w = Arc::clone(&done_cnt);
                    let cdir = cache.clone();
                    handles.push(std::thread::spawn(move || {
                        let mut worker = BridgeWorker::spawn();
                        loop {
                            if app_w.inner.lock().unwrap().scan_gen != gen {
                                break;
                            }
                            let job = { q.lock().unwrap().next() };
                            let Some(row) = job else { break };
                            // Skip if already analyzed on-demand
                            {
                                let g = app_w.inner.lock().unwrap();
                                if g.rows
                                    .iter()
                                    .find(|r| r.path == row.path)
                                    .map(|r| scanner::has_video_meta(r, &cdir))
                                    .unwrap_or(true)
                                {
                                    let d = done_w.fetch_add(1, Ordering::Relaxed) + 1;
                                    drop(g);
                                    let mut g2 = app_w.inner.lock().unwrap();
                                    if g2.scan_gen == gen {
                                        g2.bg_done = d;
                                    }
                                    continue;
                                }
                            }
                            let spath = strip_path(&cdir, &row.path).to_string_lossy().to_string();
                            let tpath = db::thumb_path(&cdir, &row.path).to_string_lossy().to_string();
                            let resp = worker.as_mut().and_then(|w| {
                                w.call(&json!({
                                    "op": "video_analyze",
                                    "path": row.path,
                                    "strip": spath,
                                    "thumb": tpath,
                                }))
                            });
                            if resp.is_none() {
                                worker = BridgeWorker::spawn();
                            }
                            let d = done_w.fetch_add(1, Ordering::Relaxed) + 1;
                            if let Some(v) = resp {
                                if v.get("error").is_none() {
                                    let mut updated = row.clone();
                                    if let Some(w) = v.get("w").and_then(|x| x.as_i64()) {
                                        updated.w = Some(w);
                                    }
                                    if let Some(h) = v.get("h").and_then(|x| x.as_i64()) {
                                        updated.h = Some(h);
                                    }
                                    if let Some(t) = v.get("taken").and_then(|x| x.as_f64()) {
                                        updated.taken = t;
                                    }
                                    if updated.thumb.is_none() && Path::new(&tpath).exists() {
                                        updated.thumb = Some(tpath);
                                    }
                                    updated.video_meta = Some(v.to_string());
                                    if let Ok(conn) = db::open_db(&cdir) {
                                        let _ = db::save_row(&conn, &updated);
                                    }
                                    let mut g = app_w.inner.lock().unwrap();
                                    if g.scan_gen != gen {
                                        break;
                                    }
                                    if let Some(slot) = g.rows.iter_mut().find(|r| r.path == updated.path) {
                                        *slot = updated;
                                    }
                                    g.bg_done = d;
                                    if d % 8 == 0 || d == total {
                                        g.regroup_locked();
                                        g.bg_ver += 1;
                                    }
                                    continue;
                                }
                            }
                            let mut g = app_w.inner.lock().unwrap();
                            if g.scan_gen == gen {
                                g.bg_done = d;
                            }
                        }
                    }));
                }
                for h in handles {
                    let _ = h.join();
                }
                let mut g = app.inner.lock().unwrap();
                if g.scan_gen != gen {
                    return;
                }
                g.regroup_locked();
                g.bg_ver += 1;
                log::event("BG", log::GREEN, &format!("Finished analyzing {} video(s) in {:.1}s", total, bg_t0.elapsed().as_secs_f64()));
            }

            // 2. Background photo quality scoring
            if !todo_photos.is_empty() {
                let total = todo_photos.len();
                let bg_t0 = Instant::now();
                log::event("BG", log::CYAN, &format!("Scoring {} photo(s) in background…", total));
                {
                    let mut g = app.inner.lock().unwrap();
                    if g.scan_gen != gen {
                        return;
                    }
                    g.bg_done = 0;
                    g.bg_total = total;
                    g.bg_phase = "Scoring photos".into();
                }
                let n_workers = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .clamp(2, 6)
                    .min(total);
                let queue = Arc::new(Mutex::new(todo_photos.into_iter()));
                let done_cnt = Arc::new(AtomicUsize::new(0));
                let pending_db: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
                let mut handles = Vec::with_capacity(n_workers);
                for _ in 0..n_workers {
                    let q = Arc::clone(&queue);
                    let app_w = Arc::clone(&app);
                    let done_w = Arc::clone(&done_cnt);
                    let pdb = Arc::clone(&pending_db);
                    let cdir = cache.clone();
                    handles.push(std::thread::spawn(move || {
                        let mut worker = BridgeWorker::spawn();
                        loop {
                            if app_w.inner.lock().unwrap().scan_gen != gen {
                                break;
                            }
                            let job = { q.lock().unwrap().next() };
                            let Some(row) = job else { break };
                            let resp = worker
                                .as_mut()
                                .and_then(|w| w.call(&json!({"op": "score", "path": row.path})));
                            if resp.is_none() {
                                worker = BridgeWorker::spawn();
                            }
                            let d = done_w.fetch_add(1, Ordering::Relaxed) + 1;
                            if let Some(v) = resp {
                                if v.get("error").is_none() {
                                    let qjson = v.to_string();
                                    let flush_batch = {
                                        let mut b = pdb.lock().unwrap();
                                        b.push((row.path.clone(), qjson.clone()));
                                        if b.len() >= 40 {
                                            Some(std::mem::take(&mut *b))
                                        } else {
                                            None
                                        }
                                    };
                                    if let Some(batch) = flush_batch {
                                        if let Ok(mut conn) = db::open_db(&cdir) {
                                            let _ = db::update_quality(&mut conn, &batch);
                                        }
                                    }
                                    let mut g = app_w.inner.lock().unwrap();
                                    if g.scan_gen != gen {
                                        break;
                                    }
                                    if let Some(slot) = g.rows.iter_mut().find(|r| r.path == row.path) {
                                        slot.quality = Some(qjson);
                                    }
                                    g.bg_done = d;
                                    if d % 60 == 0 || d == total {
                                        g.regroup_locked();
                                        g.bg_ver += 1;
                                    }
                                    continue;
                                }
                            }
                            let mut g = app_w.inner.lock().unwrap();
                            if g.scan_gen == gen {
                                g.bg_done = d;
                            }
                        }
                    }));
                }
                for h in handles {
                    let _ = h.join();
                }
                let rem = std::mem::take(&mut *pending_db.lock().unwrap());
                if !rem.is_empty() {
                    if let Ok(mut conn) = db::open_db(&cache) {
                        let _ = db::update_quality(&mut conn, &rem);
                    }
                }
                let mut g = app.inner.lock().unwrap();
                if g.scan_gen != gen {
                    return;
                }
                g.regroup_locked();
                g.bg_ver += 1;
                log::event("BG", log::GREEN, &format!("Finished scoring {} photo(s) in {:.1}s", total, bg_t0.elapsed().as_secs_f64()));
            }

            let mut g = app.inner.lock().unwrap();
            if g.scan_gen == gen {
                g.bg_done = 0;
                g.bg_total = 0;
                g.bg_phase.clear();
                g.bg_ver += 1;
            }
        });
    }
}

impl Inner {
    pub fn regroup_locked(&mut self) {
        let shots_all = grouping::build_shots(&self.rows);
        let mut photos = Vec::new();
        let mut vids = Vec::new();
        for s in shots_all {
            if s.video {
                vids.push(s);
            } else {
                photos.push(s);
            }
        }

        // Photo pipeline
        let mut pgroups = grouping::group_photos(photos.clone(), self.threshold, self.window);
        for g in &mut pgroups {
            g.shots.retain(|s| !self.skipped.contains(&s.id));
        }
        pgroups.retain(|g| g.shots.len() > 1);
        for (n, g) in pgroups.iter_mut().enumerate() {
            g.id = n;
        }
        let pgrouped: HashSet<String> = pgroups
            .iter()
            .flat_map(|g| g.shots.iter().map(|s| s.id.clone()))
            .collect();
        let mut psingles: Vec<Shot> = photos
            .into_iter()
            .filter(|s| !pgrouped.contains(&s.id))
            .collect();
        psingles.sort_by(|a, b| a.taken.total_cmp(&b.taken));
        for s in &mut psingles {
            s.identical = false;
            s.suggest_trash = false;
            s.score = grouping::assess_photo_alone(s);
        }

        // Video pipeline
        let mut vgroups = grouping::group_videos(vids.clone(), self.video_threshold, self.video_window);
        for g in &mut vgroups {
            g.shots.retain(|s| !self.video_skipped.contains(&s.id));
        }
        vgroups.retain(|g| g.shots.len() > 1);
        for (n, g) in vgroups.iter_mut().enumerate() {
            g.id = n;
        }
        let vgrouped: HashSet<String> = vgroups
            .iter()
            .flat_map(|g| g.shots.iter().map(|s| s.id.clone()))
            .collect();
        let mut vsingles: Vec<Shot> = vids
            .iter()
            .filter(|s| !vgrouped.contains(&s.id))
            .cloned()
            .collect();
        vsingles.sort_by(|a, b| a.taken.total_cmp(&b.taken));
        for s in &mut vsingles {
            s.identical = false;
            s.suggest_trash = false;
            s.score = grouping::assess_video_alone(s);
        }

        // Build full lookup map preserving group-assigned scores/flags
        let mut shots_map: HashMap<String, Shot> = HashMap::new();
        for g in &pgroups {
            for s in &g.shots {
                shots_map.insert(s.id.clone(), s.clone());
            }
        }
        for s in &psingles {
            shots_map.insert(s.id.clone(), s.clone());
        }
        for g in &vgroups {
            for s in &g.shots {
                shots_map.insert(s.id.clone(), s.clone());
            }
        }
        for s in &vsingles {
            shots_map.insert(s.id.clone(), s.clone());
        }
        let mut all_vids: Vec<Shot> = vids
            .iter()
            .filter_map(|v| shots_map.get(&v.id).cloned())
            .collect();
        all_vids.sort_by(|a, b| a.taken.total_cmp(&b.taken));

        self.groups = pgroups;
        self.singles = psingles;
        self.video_groups = vgroups;
        self.video_singles = vsingles;
        self.videos = all_vids;
        self.shots = shots_map;
    }

    pub fn phone_url(&self) -> Option<String> {
        let tok = self.phone_token.as_ref()?;
        let ip = self.phone_ip.as_ref()?;
        Some(format!("http://{}:{}/?k={}", ip, self.port, tok))
    }

    pub fn phone_connected(&self) -> bool {
        if self.phone_token.is_none() {
            return false;
        }
        if self.phone_waiters > 0 {
            return true;
        }
        self.phone_seen
            .map(|t| t.elapsed() < PHONE_CONNECTED_TTL)
            .unwrap_or(false)
    }

    pub fn state_dto(&self, remote: bool) -> StateDto {
        let vid_ids: HashSet<&str> = self.videos.iter().map(|v| v.id.as_str()).collect();
        let mut phone_sent: Vec<String> = self
            .phone_sent
            .iter()
            .filter(|id| self.shots.contains_key(*id))
            .cloned()
            .collect();
        phone_sent.sort();
        StateDto {
            status: self.status.clone(),
            root: self.root.clone(),
            error: self.error.clone(),
            done: self.done,
            total: self.total,
            phase: self.phase.clone(),
            bg_done: self.bg_done,
            bg_total: self.bg_total,
            bg_phase: self.bg_phase.clone(),
            bg_ver: self.bg_ver,
            files: self.rows.len(),
            unreadable: self.rows.iter().filter(|r| r.kind == "image" && r.dhash.is_none()).count(),
            threshold: self.threshold,
            window: self.window,
            video_threshold: self.video_threshold,
            video_window: self.video_window,
            photos: self.shots.values().filter(|s| !s.video).count(),
            videos: self.videos.len(),
            video_groups: self.video_groups.len(),
            needs_trim: self
                .videos
                .iter()
                .filter(|v| {
                    v.video_meta
                        .as_ref()
                        .and_then(|m| m.get("needs_trim"))
                        .and_then(|x| x.as_bool())
                        .unwrap_or(false)
                })
                .count(),
            junk_videos: self
                .videos
                .iter()
                .filter(|v| {
                    v.video_meta
                        .as_ref()
                        .and_then(|m| m.get("junk_clip"))
                        .and_then(|x| x.as_bool())
                        .unwrap_or(false)
                })
                .count(),
            phone: self.phone_token.is_some(),
            phone_connected: self.phone_connected(),
            phone_sent,
            skipped: self.skipped.iter().filter(|i| self.shots.contains_key(*i)).count(),
            video_skipped: self.video_skipped.iter().filter(|i| vid_ids.contains(i.as_str())).count(),
            recent: if remote { Vec::new() } else { db::recent_folders() },
            remote,
            phone_url: if remote { None } else { self.phone_url() },
        }
    }

    fn shot_dto(&self, s: &Shot) -> ShotDto {
        let root = self.root.as_deref().unwrap_or("");
        let vmeta = if s.video {
            s.video_meta.as_ref().map(|vm| {
                json!({
                    "duration": vm.get("duration").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    "fps": vm.get("fps").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    "has_audio": vm.get("has_audio").and_then(|x| x.as_bool()).unwrap_or(false),
                    "usable_ratio": vm.get("usable_ratio").and_then(|x| x.as_f64()).unwrap_or(1.0),
                    "cut_seconds": vm.get("cut_seconds").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    "needs_trim": vm.get("needs_trim").and_then(|x| x.as_bool()).unwrap_or(false),
                    "junk_clip": vm.get("junk_clip").and_then(|x| x.as_bool()).unwrap_or(false),
                    "reasons": vm.get("reasons").cloned().unwrap_or_else(|| json!([])),
                    "segments": vm.get("segments").cloned().unwrap_or_else(|| json!([])),
                    "strip_n": vm.get("strip_n").and_then(|x| x.as_i64()).unwrap_or(0),
                    "strip_w": vm.get("strip_w").and_then(|x| x.as_i64()).unwrap_or(160),
                    "strip_h": vm.get("strip_h").and_then(|x| x.as_i64()).unwrap_or(90),
                    "faces": vm.get("faces").and_then(|x| x.as_i64()).unwrap_or(0),
                    "stability": vm.get("stability").and_then(|x| x.as_i64()).unwrap_or(100),
                })
            })
        } else {
            None
        };
        ShotDto {
            id: s.id.clone(),
            name: s.name.clone(),
            folder: relpath(&s.folder, root),
            video: s.video,
            raw: s.has_raw,
            size: s.size,
            w: s.rep.w,
            h: s.rep.h,
            taken: s.taken,
            files: s.files.len(),
            original: s.rep.size,
            identical: s.identical,
            suggest: s.suggest_trash,
            thumb: s.rep.thumb.is_some(),
            score: s.score.clone(),
            skipped: if s.video {
                self.video_skipped.contains(&s.id)
            } else {
                self.skipped.contains(&s.id)
            },
            vmeta,
        }
    }

    pub fn payload_dto(&self) -> PayloadDto {
        PayloadDto {
            groups: self
                .groups
                .iter()
                .map(|g| GroupDto {
                    id: g.id,
                    kind: g.kind.clone(),
                    taken: g.taken,
                    shots: g.shots.iter().map(|s| self.shot_dto(s)).collect(),
                })
                .collect(),
            singles: self.singles.iter().map(|s| self.shot_dto(s)).collect(),
            video_groups: self
                .video_groups
                .iter()
                .map(|g| GroupDto {
                    id: g.id,
                    kind: g.kind.clone(),
                    taken: g.taken,
                    shots: g.shots.iter().map(|s| self.shot_dto(s)).collect(),
                })
                .collect(),
            video_singles: self.video_singles.iter().map(|s| self.shot_dto(s)).collect(),
            videos: self.videos.iter().map(|s| self.shot_dto(s)).collect(),
        }
    }

    fn format_inbox_item(&self, item: &InboxItem) -> Option<InboxItemDto> {
        let mut files = Vec::new();
        for id in &item.ids {
            if let Some(s) = self.shots.get(id) {
                files.push(InboxFileDto {
                    id: s.id.clone(),
                    name: s.name.clone(),
                    bytes: s.rep.size,
                    video: s.video,
                });
            }
        }
        if files.is_empty() {
            return None;
        }
        let ids: Vec<String> = files.iter().map(|f| f.id.clone()).collect();
        let names: Vec<String> = files.iter().take(3).map(|f| f.name.clone()).collect();
        let bytes: i64 = files.iter().map(|f| f.bytes).sum();
        let video = files.len() == 1 && files[0].video;
        Some(InboxItemDto {
            seq: item.seq,
            ids,
            names,
            files,
            bytes,
            video,
        })
    }
}

// ---- Security & Auth helpers ----------------------------------------------

fn is_remote(addr: SocketAddr) -> bool {
    !addr.ip().is_loopback()
}

fn check_host(headers: &HeaderMap, remote: bool, phone_ip: Option<&str>) -> bool {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    if remote {
        phone_ip.map(|ip| host == ip).unwrap_or(false)
    } else {
        host == "127.0.0.1" || host == "localhost"
    }
}

fn check_cookie(headers: &HeaderMap, port: u16, expected: &str) -> bool {
    let cname = format!("photocull_{}", port);
    let raw = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    for part in raw.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k == cname && ct_eq(v, expected) {
                return true;
            }
        }
    }
    false
}

fn check_x_token(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get("X-Token")
        .and_then(|v| v.to_str().ok())
        .map(|v| ct_eq(v, expected))
        .unwrap_or(false)
}

fn auth_get(app: &AppState, addr: SocketAddr, headers: &HeaderMap) -> Result<(bool, String), StatusCode> {
    let remote = is_remote(addr);
    let mut g = app.inner.lock().unwrap();
    if !check_host(headers, remote, g.phone_ip.as_deref()) {
        return Err(StatusCode::FORBIDDEN);
    }
    let expected = if remote {
        g.phone_token.clone().ok_or(StatusCode::FORBIDDEN)?
    } else {
        g.token.clone()
    };
    if !check_cookie(headers, g.port, &expected) {
        return Err(StatusCode::FORBIDDEN);
    }
    if remote {
        g.phone_seen = Some(Instant::now());
    }
    Ok((remote, expected))
}

fn auth_post(app: &AppState, addr: SocketAddr, headers: &HeaderMap) -> Result<bool, StatusCode> {
    let remote = is_remote(addr);
    let g = app.inner.lock().unwrap();
    if !check_host(headers, remote, g.phone_ip.as_deref()) {
        return Err(StatusCode::FORBIDDEN);
    }
    let expected = if remote {
        g.phone_token.as_deref().ok_or(StatusCode::FORBIDDEN)?
    } else {
        g.token.as_str()
    };
    if !check_cookie(headers, g.port, expected) || !check_x_token(headers, expected) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(remote)
}

async fn security_headers(req: axum::extract::Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert("X-Frame-Options", HeaderValue::from_static("DENY"));
    h.insert("X-Content-Type-Options", HeaderValue::from_static("nosniff"));
    h.insert("Referrer-Policy", HeaderValue::from_static("no-referrer"));
    h.insert(
        "Content-Security-Policy",
        HeaderValue::from_static(
            "default-src 'none'; img-src 'self'; media-src 'self'; connect-src 'self'; \
             style-src 'unsafe-inline'; script-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    resp
}

fn denied_response(remote: bool) -> Response {
    let hint = if remote {
        "On the Mac, click Phone and scan the QR code again."
    } else {
        "Open the link printed in the terminal where photocull is running."
    };
    let html = DENIED_HTML.replace("__HINT__", hint);
    (
        StatusCode::FORBIDDEN,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        html,
    )
        .into_response()
}

// ---- File streaming with HTTP Range support -------------------------------

fn serve_file(path: &Path, headers: &HeaderMap, ctype: Option<&str>, download: bool, cache: bool) -> Response {
    let Ok(meta) = fs::metadata(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let size = meta.len();
    if size == 0 {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut start: u64 = 0;
    let mut end: u64 = size - 1;
    let mut status = StatusCode::OK;

    if let Some(rng) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some(spec) = rng.strip_prefix("bytes=") {
            let first = spec.split(',').next().unwrap_or("");
            if let Some((a, b)) = first.split_once('-') {
                if !a.is_empty() {
                    let Ok(s) = a.parse::<u64>() else {
                        return StatusCode::BAD_REQUEST.into_response();
                    };
                    let e = if b.is_empty() {
                        size - 1
                    } else {
                        match b.parse::<u64>() {
                            Ok(v) => v,
                            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
                        }
                    };
                    start = s;
                    end = e.min(size - 1);
                } else {
                    let Ok(suffix) = b.parse::<u64>() else {
                        return StatusCode::BAD_REQUEST.into_response();
                    };
                    start = size.saturating_sub(suffix);
                }
                if start > end {
                    return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                }
                status = StatusCode::PARTIAL_CONTENT;
            }
        }
    }

    let len = end - start + 1;
    let Ok(mut f) = File::open(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if f.seek(SeekFrom::Start(start)).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let mut buf = vec![0u8; len as usize];
    if f.read_exact(&mut buf).is_err() {
        // Fallback read up to EOF
        buf.clear();
        let _ = f.seek(SeekFrom::Start(start));
        let _ = f.take(len).read_to_end(&mut buf);
    }

    let mime = ctype
        .map(String::from)
        .unwrap_or_else(|| mime_guess::from_path(path).first_or_octet_stream().to_string());
    let mut resp = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, buf.len().to_string())
        .header(
            header::CACHE_CONTROL,
            if cache { "private, max-age=3600" } else { "no-store" },
        );
    if status == StatusCode::PARTIAL_CONTENT {
        resp = resp.header(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", start, end, size),
        );
    }
    if download {
        let name = path.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
        let plain: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || "._- ".contains(c) { c } else { '_' })
            .collect();
        let encoded = urlencoding::encode(&name);
        resp = resp.header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"; filename*=UTF-8''{}", plain, encoded),
        );
    }
    resp.body(Body::from(buf)).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

// ---- Handlers -------------------------------------------------------------

async fn get_index(
    State(app): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let remote = is_remote(addr);
    let (expected, port, signing_in, authed) = {
        let mut g = app.inner.lock().unwrap();
        if !check_host(&headers, remote, g.phone_ip.as_deref()) {
            return StatusCode::FORBIDDEN.into_response();
        }
        let exp = if remote {
            g.phone_token.clone()
        } else {
            Some(g.token.clone())
        };
        let Some(expected) = exp else {
            return denied_response(remote);
        };
        let signing_in = q.get("k").map(|k| ct_eq(k, &expected)).unwrap_or(false);
        let authed = check_cookie(&headers, g.port, &expected);
        if (signing_in || authed) && remote {
            g.phone_seen = Some(Instant::now());
        }
        (expected, g.port, signing_in, authed)
    };
    if !signing_in && !authed {
        return denied_response(remote);
    }
    let html_path = bridge::repo_root().join("photocull").join("web").join("index.html");
    let Ok(raw) = fs::read_to_string(html_path) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "index.html missing").into_response();
    };
    let body = raw.replace("__TOKEN__", &expected);
    let mut b = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store");
    if signing_in {
        b = b.header(
            header::SET_COOKIE,
            format!("photocull_{}={}; HttpOnly; SameSite=Lax; Path=/", port, expected),
        );
    }
    b.body(Body::from(body)).unwrap()
}

async fn get_state(
    State(app): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let Ok((remote, _)) = auth_get(&app, addr, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let dto = app.inner.lock().unwrap().state_dto(remote);
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(dto),
    )
        .into_response()
}

async fn get_groups(
    State(app): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if auth_get(&app, addr, &headers).is_err() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let dto = app.inner.lock().unwrap().payload_dto();
    ([(header::CACHE_CONTROL, "no-store")], Json(dto)).into_response()
}

async fn get_qr(
    State(app): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let Ok((remote, _)) = auth_get(&app, addr, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if remote {
        return StatusCode::NOT_FOUND.into_response();
    }
    let qr = app.inner.lock().unwrap().phone_qr.clone();
    match qr {
        Some(bytes) => (
            [
                (header::CONTENT_TYPE, "image/png"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn get_phone_inbox(
    State(app): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Ok((remote, _)) = auth_get(&app, addr, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if !remote {
        return StatusCode::FORBIDDEN.into_response();
    }
    let init = q.get("init").map(|v| v == "1").unwrap_or(false);
    let after: Option<u64> = match q.get("after") {
        None => None,
        Some(s) => match s.parse::<u64>() {
            Ok(v) => Some(v),
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        },
    };
    let wait_secs: u64 = match q.get("wait") {
        None => 0,
        Some(s) => match s.parse::<u64>() {
            Ok(v) => v.min(PHONE_POLL_MAX),
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        },
    };

    if init {
        let mut g = app.inner.lock().unwrap();
        if g.phone_token.is_none() {
            return StatusCode::FORBIDDEN.into_response();
        }
        g.phone_seen = Some(Instant::now());
        let mut items = Vec::new();
        let inbox_snapshot: Vec<InboxItem> = g.phone_inbox.clone();
        for item in &inbox_snapshot {
            if !item.delivered {
                if let Some(dto) = g.format_inbox_item(item) {
                    items.push(dto);
                }
            }
        }
        for item in &mut g.phone_inbox {
            item.delivered = true;
        }
        return (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"seq": g.phone_seq, "items": items})),
        )
            .into_response();
    }

    let deadline = Instant::now() + Duration::from_secs(wait_secs);
    let target_after = {
        let mut g = app.inner.lock().unwrap();
        if g.phone_token.is_none() {
            return StatusCode::FORBIDDEN.into_response();
        }
        g.phone_seen = Some(Instant::now());
        after.unwrap_or(g.phone_seq)
    };

    // Immediate check
    let collect = |g: &mut Inner| -> Vec<InboxItemDto> {
        let snap: Vec<InboxItem> = g.phone_inbox.clone();
        let mut out = Vec::new();
        for item in &snap {
            if item.seq > target_after {
                if let Some(dto) = g.format_inbox_item(item) {
                    out.push(dto);
                }
            }
        }
        for item in &mut g.phone_inbox {
            if item.seq > target_after {
                item.delivered = true;
            }
        }
        out
    };

    {
        let mut g = app.inner.lock().unwrap();
        let items = collect(&mut g);
        if !items.is_empty() || wait_secs == 0 {
            return (
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({"seq": g.phone_seq, "items": items})),
            )
                .into_response();
        }
        g.phone_waiters += 1;
    }

    // Async long-poll using tokio::sync::Notify (zero OS threads blocked!)
    loop {
        let notified = app.inbox_notify.notified();
        {
            let mut g = app.inner.lock().unwrap();
            if g.phone_token.is_none() {
                g.phone_waiters = g.phone_waiters.saturating_sub(1);
                return StatusCode::FORBIDDEN.into_response();
            }
            let items = collect(&mut g);
            if !items.is_empty() || Instant::now() >= deadline {
                g.phone_waiters = g.phone_waiters.saturating_sub(1);
                g.phone_seen = Some(Instant::now());
                return (
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(json!({"seq": g.phone_seq, "items": items})),
                )
                    .into_response();
            }
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        let _ = tokio::time::timeout(rem, notified).await;
    }
}

async fn get_download_zip(
    State(app): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if auth_get(&app, addr, &headers).is_err() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let raw = q.get("ids").map(|s| s.as_str()).unwrap_or("");
    let mut seen = HashSet::new();
    let ids: Vec<String> = raw
        .split(',')
        .filter(|s| !s.is_empty() && seen.insert(s.to_string()))
        .take(MAX_ZIP_SHOTS)
        .map(String::from)
        .collect();
    let (paths, root) = {
        let g = app.inner.lock().unwrap();
        let root = g.root.clone().unwrap_or_default();
        let ps: Vec<String> = ids
            .iter()
            .filter_map(|id| g.shots.get(id))
            .map(|s| s.rep.path.clone())
            .filter(|p| Path::new(p).exists())
            .collect();
        (ps, root)
    };
    if paths.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let count = paths.len();
    let zip_bytes = tokio::task::spawn_blocking(move || -> Option<Vec<u8>> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for p in &paths {
                let name = relpath(p, &root);
                if zw.start_file(name, opts).is_err() {
                    continue;
                }
                if let Ok(mut f) = File::open(p) {
                    let _ = std::io::copy(&mut f, &mut zw);
                }
            }
            let _ = zw.finish();
        }
        Some(cursor.into_inner())
    })
    .await
    .ok()
    .flatten();

    match zip_bytes {
        Some(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/zip")
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"photocull-{}-photos.zip\"", count),
            )
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(bytes))
            .unwrap(),
        None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn get_asset(
    State(app): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxPath((kind, shot_id)): AxPath<(String, String)>,
) -> Response {
    if auth_get(&app, addr, &headers).is_err() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (shot, cache) = {
        let g = app.inner.lock().unwrap();
        (g.shots.get(&shot_id).cloned(), g.cache.clone())
    };
    let Some(shot) = shot else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match kind.as_str() {
        "thumb" => match shot.rep.thumb {
            Some(p) => serve_file(Path::new(&p), &headers, Some("image/jpeg"), false, true),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        "strip" => match cache {
            Some(c) if shot.video => {
                let p = strip_path(&c, &shot.rep.path);
                serve_file(&p, &headers, Some("image/jpeg"), false, true)
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        },
        "preview" => {
            if shot.video {
                return match shot.rep.thumb {
                    Some(p) => serve_file(Path::new(&p), &headers, Some("image/jpeg"), false, true),
                    None => StatusCode::NOT_FOUND.into_response(),
                };
            }
            let Some(c) = cache else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let dest = c.join("previews").join(format!("{}.jpg", shot.id));
            if !dest.exists() {
                let longest = shot.rep.w.unwrap_or(0).max(shot.rep.h.unwrap_or(0));
                let target_px = if longest > 0 { longest.min(PREVIEW_PX) } else { PREVIEW_PX };
                let src = shot.rep.path.clone();
                let dst_s = dest.to_string_lossy().to_string();
                let ok = tokio::task::spawn_blocking(move || {
                    bridge::make_preview(&src, &dst_s, target_px, 85)
                })
                .await
                .unwrap_or(false);
                if ok {
                    let should_prune = {
                        let mut g = app.inner.lock().unwrap();
                        g.new_previews += 1;
                        g.new_previews % 25 == 0
                    };
                    if should_prune {
                        db::prune_previews(&c, None, PREVIEW_CACHE_BYTES);
                    }
                } else if let Some(t) = shot.rep.thumb {
                    return serve_file(Path::new(&t), &headers, Some("image/jpeg"), false, true);
                }
            }
            serve_file(&dest, &headers, Some("image/jpeg"), false, true)
        }
        "media" => serve_file(Path::new(&shot.rep.path), &headers, None, false, false),
        "download" => serve_file(Path::new(&shot.rep.path), &headers, None, true, false),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

// ---- POST API handlers ----------------------------------------------------

async fn post_api(
    State(app): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    AxPath(endpoint): AxPath<String>,
    body: String,
) -> Response {
    let Ok(remote) = auth_post(&app, addr, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let data: Value = if body.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str::<Value>(&body) {
            Ok(v) if v.is_object() => v,
            _ => return StatusCode::BAD_REQUEST.into_response(),
        }
    };

    let path = format!("/api/{}", endpoint);
    if remote {
        let root = app.inner.lock().unwrap().root.clone();
        let reopen = path == "/api/open"
            && data.get("path").and_then(|v| v.as_str()) == root.as_deref();
        let allowed = matches!(
            path.as_str(),
            "/api/settings"
                | "/api/video/settings"
                | "/api/trash"
                | "/api/skip"
                | "/api/video/skip"
                | "/api/undo"
        ) || reopen;
        if !allowed {
            return StatusCode::FORBIDDEN.into_response();
        }
        app.inner.lock().unwrap().phone_seen = Some(Instant::now());
    }

    match path.as_str() {
        "/api/phone" => {
            let turn_on = data.get("on").and_then(|v| v.as_bool()).unwrap_or(false);
            if turn_on {
                let err = phone_on(&app).await;
                let g = app.inner.lock().unwrap();
                Json(json!({"error": err, "on": g.phone_token.is_some(), "url": g.phone_url()}))
                    .into_response()
            } else {
                phone_off(&app);
                Json(json!({"error": null, "on": false, "url": null})).into_response()
            }
        }
        "/api/phone/send" => {
            let Some(arr) = data.get("ids").and_then(|v| v.as_array()) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let mut ids = Vec::with_capacity(arr.len());
            for v in arr {
                let Some(s) = v.as_str() else {
                    return StatusCode::BAD_REQUEST.into_response();
                };
                ids.push(s.to_string());
            }
            let resp = {
                let mut g = app.inner.lock().unwrap();
                if g.phone_token.is_none() {
                    json!({"error": "Turn on Phone access first."})
                } else {
                    let mut seen = HashSet::new();
                    let existing: Vec<Shot> = ids
                        .into_iter()
                        .filter(|id| seen.insert(id.clone()))
                        .filter_map(|id| g.shots.get(&id).cloned())
                        .filter(|s| Path::new(&s.rep.path).exists())
                        .collect();
                    if existing.is_empty() {
                        json!({"error": "Those files are no longer available."})
                    } else {
                        let unsent: Vec<Shot> = existing
                            .iter()
                            .filter(|s| !g.phone_sent.contains(&s.id))
                            .cloned()
                            .collect();
                        let skipped = existing.len() - unsent.len();
                        if unsent.is_empty() {
                            json!({
                                "seq": g.phone_seq, "count": 0, "skipped": skipped,
                                "sent_ids": [], "bytes": 0, "connected": g.phone_connected()
                            })
                        } else if unsent.len() > MAX_ZIP_SHOTS {
                            json!({"error": format!("Choose {} photos or fewer for one send.", MAX_ZIP_SHOTS)})
                        } else {
                            g.phone_seq += 1;
                            let seq = g.phone_seq;
                            let sent_ids: Vec<String> = unsent.iter().map(|s| s.id.clone()).collect();
                            let bytes: i64 = unsent.iter().map(|s| s.rep.size).sum();
                            for id in &sent_ids {
                                g.phone_sent.insert(id.clone());
                            }
                            g.phone_inbox.push(InboxItem {
                                seq,
                                ids: sent_ids.clone(),
                                delivered: false,
                            });
                            if g.phone_inbox.len() > MAX_INBOX {
                                let drain = g.phone_inbox.len() - MAX_INBOX;
                                g.phone_inbox.drain(..drain);
                            }
                            let connected = g.phone_connected();
                            log::event("PHONE", log::MAGENTA, &format!("Sent {} original file(s) ({}) to phone", sent_ids.len(), log::fmt_size(bytes)));
                            app.inbox_notify.notify_waiters();
                            json!({
                                "seq": seq, "count": sent_ids.len(), "skipped": skipped,
                                "sent_ids": sent_ids, "bytes": bytes, "connected": connected
                            })
                        }
                    }
                }
            };
            Json(resp).into_response()
        }
        "/api/pick" => {
            let p = tokio::task::spawn_blocking(bridge::pick_folder)
                .await
                .ok()
                .flatten();
            Json(json!({"path": p})).into_response()
        }
        "/api/open" => {
            let p = data.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let rescan = data.get("rescan").and_then(|v| v.as_bool()).unwrap_or(false);
            let err = app.open_folder(p, rescan);
            Json(json!({"error": err})).into_response()
        }
        "/api/settings" => {
            let mut g = app.inner.lock().unwrap();
            let t = data
                .get("threshold")
                .and_then(|v| v.as_i64())
                .unwrap_or(g.threshold as i64) as i32;
            let w = data
                .get("window")
                .and_then(|v| v.as_i64())
                .unwrap_or(g.window as i64) as i32;
            g.threshold = t.clamp(2, 16);
            g.window = w.clamp(1, 600);
            if g.status == "ready" {
                g.regroup_locked();
            }
            Json(g.state_dto(remote)).into_response()
        }
        "/api/video/settings" => {
            let mut g = app.inner.lock().unwrap();
            let t = data
                .get("threshold")
                .and_then(|v| v.as_i64())
                .unwrap_or(g.video_threshold as i64) as i32;
            let w = data
                .get("window")
                .and_then(|v| v.as_i64())
                .unwrap_or(g.video_window as i64) as i32;
            g.video_threshold = t.clamp(2, 16);
            g.video_window = w.clamp(5, 3600);
            if g.status == "ready" {
                g.regroup_locked();
            }
            Json(g.state_dto(remote)).into_response()
        }
        "/api/skip" | "/api/video/skip" => {
            let for_video = path == "/api/video/skip";
            let skip_flag = data.get("skip").and_then(|v| v.as_bool()).unwrap_or(true);
            let ids_opt = match data.get("ids") {
                None | Some(Value::Null) => None,
                Some(Value::Array(arr)) => {
                    let mut v = Vec::new();
                    for x in arr {
                        let Some(s) = x.as_str() else {
                            return StatusCode::BAD_REQUEST.into_response();
                        };
                        v.push(s.to_string());
                    }
                    Some(v)
                }
                _ => return StatusCode::BAD_REQUEST.into_response(),
            };
            let mut g = app.inner.lock().unwrap();
            match (ids_opt, skip_flag) {
                (None, false) => {
                    if for_video {
                        g.video_skipped.clear();
                    } else {
                        g.skipped.clear();
                    }
                }
                (Some(ids), true) => {
                    let valid: Vec<String> = ids
                        .into_iter()
                        .filter(|i| g.shots.get(i).map(|s| s.video == for_video).unwrap_or(false))
                        .collect();
                    if for_video {
                        g.video_skipped.extend(valid);
                    } else {
                        g.skipped.extend(valid);
                    }
                }
                (Some(ids), false) => {
                    for id in ids {
                        if for_video {
                            g.video_skipped.remove(&id);
                        } else {
                            g.skipped.remove(&id);
                        }
                    }
                }
                _ => {}
            }
            if g.status == "ready" {
                g.regroup_locked();
            }
            Json(g.state_dto(remote)).into_response()
        }
        "/api/trash" => {
            let Some(arr) = data.get("ids").and_then(|v| v.as_array()) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let ids: Vec<String> = arr.iter().filter_map(|v| v.as_str().map(String::from)).collect();
            let app_c = Arc::clone(&app);
            let res = tokio::task::spawn_blocking(move || do_trash(&app_c, &ids))
                .await
                .unwrap_or_else(|_| json!({"trashed": 0, "files": 0, "failed": [], "undo": false}));
            Json(res).into_response()
        }
        "/api/undo" => {
            let app_c = Arc::clone(&app);
            let res = tokio::task::spawn_blocking(move || do_undo(&app_c))
                .await
                .unwrap_or_else(|_| json!({"restored": 0, "missing": 0}));
            Json(res).into_response()
        }
        "/api/video/analyze" => {
            let Some(sid) = data.get("id").and_then(|v| v.as_str()).map(String::from) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let app_c = Arc::clone(&app);
            let res = tokio::task::spawn_blocking(move || do_analyze_video(&app_c, &sid))
                .await
                .unwrap_or_else(|_| json!({"ok": false}));
            Json(res).into_response()
        }
        "/api/video/trim" => {
            let Some(sid) = data.get("id").and_then(|v| v.as_str()).map(String::from) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let Some(arr) = data.get("keep").and_then(|v| v.as_array()) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let mut ranges = Vec::new();
            for item in arr {
                let Some(pair) = item.as_array() else {
                    return StatusCode::BAD_REQUEST.into_response();
                };
                if pair.len() != 2 {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                let (Some(s), Some(e)) = (pair[0].as_f64(), pair[1].as_f64()) else {
                    return StatusCode::BAD_REQUEST.into_response();
                };
                if e - s >= 0.05 {
                    ranges.push([(s.max(0.0) * 1000.0).round() / 1000.0, (e.max(0.0) * 1000.0).round() / 1000.0]);
                }
            }
            let app_c = Arc::clone(&app);
            let res = tokio::task::spawn_blocking(move || do_trim(&app_c, &sid, &ranges))
                .await
                .unwrap_or_else(|_| json!({"error": "Trim task failed."}));
            Json(res).into_response()
        }
        "/api/video/autotrim" => {
            let Some(arr) = data.get("ids").and_then(|v| v.as_array()) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let ids: Vec<String> = arr.iter().filter_map(|v| v.as_str().map(String::from)).collect();
            let app_c = Arc::clone(&app);
            let res = tokio::task::spawn_blocking(move || do_autotrim(&app_c, &ids))
                .await
                .unwrap_or_else(|_| json!({"trimmed": 0, "failed": 0, "saved": 0, "undo": false}));
            Json(res).into_response()
        }
        "/api/quit" => {
            phone_off(&app);
            {
                let mut g = app.inner.lock().unwrap();
                g.scan_gen += 1; // cancel any active background workers cleanly
            }
            let app_c = Arc::clone(&app);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                app_c.shutdown_notify.notify_waiters();
            });
            Json(json!({"ok": true})).into_response()
        }
        "/api/reveal" | "/api/play" => {
            let sid = data.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let p = app
                .inner
                .lock()
                .unwrap()
                .shots
                .get(sid)
                .map(|s| s.rep.path.clone());
            if let Some(fp) = p {
                let mut cmd = std::process::Command::new("open");
                if path == "/api/reveal" {
                    cmd.arg("-R");
                }
                let _ = cmd.arg(fp).spawn();
                Json(json!({"ok": true})).into_response()
            } else {
                Json(json!({"ok": false})).into_response()
            }
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn do_trash(app: &AppState, ids: &[String]) -> Value {
    let (shots, paths, cache) = {
        let g = app.inner.lock().unwrap();
        let shots: Vec<Shot> = ids
            .iter()
            .filter_map(|i| g.shots.get(i).cloned())
            .collect();
        let paths: Vec<String> = shots
            .iter()
            .flat_map(|s| s.files.iter().map(|f| f.path.clone()))
            .collect();
        (shots, paths, g.cache.clone())
    };
    let (failed_vec, landed) = bridge::move_to_trash(&paths);
    let failed: HashSet<String> = failed_vec.iter().cloned().collect();
    let moved: HashSet<String> = landed.keys().cloned().collect();

    if let Some(c) = &cache {
        if let Ok(mut conn) = db::open_db(c) {
            let moved_sorted: Vec<String> = moved.iter().cloned().collect();
            db::forget(&mut conn, &moved_sorted, true);
        }
        for s in &shots {
            let _ = fs::remove_file(c.join("previews").join(format!("{}.jpg", s.id)));
        }
    }

    let mut g = app.inner.lock().unwrap();
    let trashed_rows: Vec<FileRow> = g
        .rows
        .iter()
        .filter(|r| moved.contains(&r.path))
        .cloned()
        .collect();
    g.last_trash = Some(TrashBatch {
        rows: trashed_rows,
        landed: landed.clone(),
    });
    g.last_trim = None;
    g.rows.retain(|r| !moved.contains(&r.path));
    g.regroup_locked();
    let gone = shots
        .iter()
        .filter(|s| !s.files.iter().any(|f| failed.contains(&f.path)))
        .count();
    let mut failed_sorted: Vec<String> = failed.into_iter().collect();
    failed_sorted.sort();
    log::event(
        "TRASH",
        log::YELLOW,
        &format!(
            "Moved {} file(s) to Trash{}",
            moved.len(),
            if failed_sorted.is_empty() { String::new() } else { format!(" ({} failed)", failed_sorted.len()) }
        ),
    );
    json!({
        "trashed": gone,
        "files": moved.len(),
        "failed": failed_sorted,
        "undo": !moved.is_empty(),
    })
}

fn do_analyze_video(app: &AppState, sid: &str) -> Value {
    let (row, cache) = {
        let g = app.inner.lock().unwrap();
        let Some(shot) = g.shots.get(sid) else {
            return json!({"ok": false});
        };
        if !shot.video {
            return json!({"ok": false});
        }
        let Some(c) = g.cache.clone() else {
            return json!({"ok": false});
        };
        if scanner::has_video_meta(&shot.rep, &c) {
            return json!({"ok": true, "cached": true});
        }
        (shot.rep.clone(), c)
    };
    if let Some(updated) = scanner::analyze_one_video(&row, &cache) {
        let mut g = app.inner.lock().unwrap();
        if let Some(slot) = g.rows.iter_mut().find(|r| r.path == updated.path) {
            *slot = updated;
        }
        g.regroup_locked();
        g.bg_ver += 1;
        return json!({"ok": true});
    }
    json!({"ok": false})
}

fn trim_one(app: &AppState, sid: &str, keep: &[[f64; 2]]) -> Result<(Value, TrimEntry), String> {
    if keep.is_empty() {
        return Err("Nothing left to keep — trash the whole clip instead.".into());
    }
    let (orig_path, old_row, cache) = {
        let g = app.inner.lock().unwrap();
        let shot = g.shots.get(sid).ok_or("Video not found.")?;
        if !shot.video {
            return Err("Not a video.".into());
        }
        (shot.rep.path.clone(), shot.rep.clone(), g.cache.clone())
    };
    if !Path::new(&orig_path).exists() {
        return Err("Video file no longer exists.".into());
    }
    let mut sorted = keep.to_vec();
    sorted.sort_by(|a, b| a[0].total_cmp(&b[0]));

    let p = Path::new(&orig_path);
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_else(|| ".mov".into());
    let tmp = p
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(".photocull-trim-{:x}{}", rand::random::<u64>(), ext));
    let tmp_str = tmp.to_string_lossy().to_string();

    let res = bridge::trim_video(&orig_path, &tmp_str, &sorted);
    let ok = res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false)
        && fs::metadata(&tmp).map(|m| m.len() > 0).unwrap_or(false);
    if !ok {
        let _ = fs::remove_file(&tmp);
        let msg = res
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("Trim export failed.")
            .to_string();
        return Err(msg);
    }

    let (failed, landed) = bridge::move_to_trash(&[orig_path.clone()]);
    if !failed.is_empty() || !landed.contains_key(&orig_path) {
        let _ = fs::remove_file(&tmp);
        return Err("Could not move original video to Trash.".into());
    }
    if let Err(e) = fs::rename(&tmp, &orig_path) {
        bridge::put_back(&landed);
        let _ = fs::remove_file(&tmp);
        return Err(format!("Could not save trimmed video: {}", e));
    }

    let new_row = if let Some(c) = &cache {
        scanner::reprocess_video(&orig_path, c).unwrap_or_else(|| old_row.clone())
    } else {
        old_row.clone()
    };

    {
        let mut g = app.inner.lock().unwrap();
        for r in &mut g.rows {
            if r.path == orig_path {
                *r = new_row.clone();
                break;
            }
        }
        if let Some(c) = &cache {
            scanner::fill_qhashes(&mut g.rows, c);
        }
        g.regroup_locked();
        g.bg_ver += 1;
    }

    let info = json!({
        "ok": true,
        "duration": res.get("duration"),
        "preset": res.get("preset"),
        "old_size": old_row.size,
        "new_size": new_row.size,
        "undo": landed.get(&orig_path).and_then(|x| x.as_ref()).is_some(),
    });
    log::event(
        "TRIM",
        log::CYAN,
        &format!(
            "Saved trimmed clip ({:.1}s · {}) — original moved to Trash",
            res.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0),
            res.get("preset").and_then(|v| v.as_str()).unwrap_or("ok")
        ),
    );
    let entry = TrimEntry {
        path: orig_path,
        landed,
        old_row,
    };
    Ok((info, entry))
}

fn do_trim(app: &AppState, sid: &str, keep: &[[f64; 2]]) -> Value {
    match trim_one(app, sid, keep) {
        Ok((info, entry)) => {
            let mut g = app.inner.lock().unwrap();
            g.last_trim = Some(vec![entry]);
            g.last_trash = None;
            info
        }
        Err(msg) => json!({"error": msg}),
    }
}

fn do_autotrim(app: &AppState, ids: &[String]) -> Value {
    let mut entries = Vec::new();
    let mut failed = 0usize;
    let mut saved: i64 = 0;
    let mut seen = HashSet::new();
    for sid in ids {
        if !seen.insert(sid.clone()) {
            continue;
        }
        let keep: Option<Vec<[f64; 2]>> = {
            let g = app.inner.lock().unwrap();
            g.shots.get(sid).and_then(|s| {
                let vm = s.video_meta.as_ref()?;
                if !vm.get("needs_trim").and_then(|v| v.as_bool()).unwrap_or(false) {
                    return None;
                }
                let segs = vm.get("segments")?.as_array()?;
                let ranges: Vec<[f64; 2]> = segs
                    .iter()
                    .filter(|seg| !seg.get("cut").and_then(|v| v.as_bool()).unwrap_or(false))
                    .filter_map(|seg| {
                        Some([seg.get("start")?.as_f64()?, seg.get("end")?.as_f64()?])
                    })
                    .filter(|r| r[1] - r[0] >= 0.05)
                    .collect();
                if ranges.is_empty() { None } else { Some(ranges) }
            })
        };
        let Some(ranges) = keep else { continue };
        match trim_one(app, sid, &ranges) {
            Ok((info, entry)) => {
                let old_sz = info.get("old_size").and_then(|v| v.as_i64()).unwrap_or(0);
                let new_sz = info.get("new_size").and_then(|v| v.as_i64()).unwrap_or(0);
                saved += (old_sz - new_sz).max(0);
                entries.push(entry);
            }
            Err(_) => failed += 1,
        }
    }
    let count = entries.len();
    if !entries.is_empty() {
        let mut g = app.inner.lock().unwrap();
        g.last_trim = Some(entries);
        g.last_trash = None;
    }
    json!({"trimmed": count, "failed": failed, "saved": saved, "undo": count > 0})
}

fn do_undo(app: &AppState) -> Value {
    let (trim_batch, trash_batch, cache) = {
        let mut g = app.inner.lock().unwrap();
        (g.last_trim.take(), g.last_trash.take(), g.cache.clone())
    };
    if let Some(entries) = trim_batch {
        let mut restored = 0usize;
        let mut missing = 0usize;
        for entry in entries {
            let Some(Some(trashed)) = entry.landed.get(&entry.path) else {
                missing += 1;
                continue;
            };
            if !Path::new(trashed).exists() {
                missing += 1;
                continue;
            }
            let _ = fs::remove_file(&entry.path);
            if fs::rename(trashed, &entry.path).is_ok() {
                restored += 1;
                let restored_row = if let Some(c) = &cache {
                    scanner::reprocess_video(&entry.path, c).unwrap_or(entry.old_row)
                } else {
                    entry.old_row
                };
                let mut g = app.inner.lock().unwrap();
                for r in &mut g.rows {
                    if r.path == entry.path {
                        *r = restored_row.clone();
                        break;
                    }
                }
            } else {
                missing += 1;
            }
        }
        let mut g = app.inner.lock().unwrap();
        g.regroup_locked();
        g.bg_ver += 1;
        return json!({"restored": restored, "missing": missing, "kind": "trim"});
    }
    if let Some(batch) = trash_batch {
        let total = batch.landed.len();
        let put = bridge::put_back(&batch.landed);
        let put_set: HashSet<String> = put.into_iter().collect();
        let rows: Vec<FileRow> = batch
            .rows
            .into_iter()
            .filter(|r| put_set.contains(&r.path))
            .collect();
        if let Some(c) = &cache {
            if let Ok(mut conn) = db::open_db(c) {
                let _ = db::save_rows_batch(&mut conn, &rows);
            }
        }
        let mut g = app.inner.lock().unwrap();
        g.rows.extend(rows);
        g.regroup_locked();
        return json!({"restored": put_set.len(), "missing": total - put_set.len(), "kind": "trash"});
    }
    json!({"restored": 0, "missing": 0})
}

// ---- Phone LAN listener lifecycle -----------------------------------------

async fn phone_on(app: &Arc<AppState>) -> Option<String> {
    {
        let g = app.inner.lock().unwrap();
        if g.phone_token.is_some() {
            return None;
        }
    }
    let Some(ip) = bridge::lan_address() else {
        return Some("This Mac is not connected to a network.".into());
    };
    let port = app.inner.lock().unwrap().port;
    let parsed_ip: IpAddr = match ip.parse() {
        Ok(x) => x,
        Err(e) => return Some(format!("Invalid LAN address: {}", e)),
    };
    let listener = match TcpListener::bind(SocketAddr::new(parsed_ip, port)).await {
        Ok(l) => l,
        Err(e) => return Some(format!("Could not open the network port: {}", e)),
    };
    let token = random_token();
    let url = format!("http://{}:{}/?k={}", ip, port, token);
    let qr = bridge::qr_png(&url);
    log::event(
        "PHONE",
        log::MAGENTA,
        &format!("Enabled — {}", log::paint(&format!("{}{}", log::CYAN, log::UNDERLINE), &url)),
    );
    let (tx, rx) = oneshot::channel::<()>();

    {
        let mut g = app.inner.lock().unwrap();
        g.phone_ip = Some(ip);
        g.phone_token = Some(token);
        g.phone_qr = qr;
        g.phone_shutdown = Some(tx);
    }

    let router = build_router(Arc::clone(app));
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async {
            let _ = rx.await;
        })
        .await;
    });
    None
}

fn phone_off(app: &AppState) {
    let tx = {
        let mut g = app.inner.lock().unwrap();
        g.phone_token = None;
        g.phone_ip = None;
        g.phone_qr = None;
        g.phone_seen = None;
        g.phone_inbox.clear();
        g.phone_sent.clear();
        g.phone_shutdown.take()
    };
    app.inbox_notify.notify_waiters();
    if let Some(tx) = tx {
        log::event("PHONE", log::DIM, "Disabled");
        let _ = tx.send(());
    }
}

pub fn build_router(app: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(get_index))
        .route("/api/state", get(get_state))
        .route("/api/groups", get(get_groups))
        .route("/api/phone/qr.png", get(get_qr))
        .route("/api/phone/inbox", get(get_phone_inbox))
        .route("/download.zip", get(get_download_zip))
        .route("/:kind/:shot_id", get(get_asset))
        .route("/api/*endpoint", post(post_api))
        .layer(middleware::from_fn(security_headers))
        .with_state(app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn make_headers(host: &str, cookie: Option<&str>, x_token: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        if let Some(c) = cookie {
            h.insert(header::COOKIE, HeaderValue::from_str(c).unwrap());
        }
        if let Some(t) = x_token {
            h.insert("X-Token", HeaderValue::from_str(t).unwrap());
        }
        h
    }

    #[tokio::test]
    async fn test_quit_requires_local_cookie_and_token_and_blocks_remote_phone() {
        let app = AppState::new(8777);
        let mac_tok = app.token();
        let phone_tok = "phone-secret-token".to_string();
        let phone_ip = "192.0.2.10".to_string();
        {
            let mut g = app.inner.lock().unwrap();
            g.phone_token = Some(phone_tok.clone());
            g.phone_ip = Some(phone_ip.clone());
        }

        let local_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 55000);
        let remote_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 50)), 55001);
        let mac_cookie = format!("photocull_8777={}", mac_tok);
        let phone_cookie = format!("photocull_8777={}", phone_tok);

        // 1. Missing auth -> 403
        let r = post_api(
            State(Arc::clone(&app)),
            ConnectInfo(local_addr),
            make_headers("127.0.0.1:8777", None, None),
            AxPath("quit".into()),
            "{}".into(),
        )
        .await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);

        // 2. Cookie without X-Token (CSRF attempt) -> 403
        let r = post_api(
            State(Arc::clone(&app)),
            ConnectInfo(local_addr),
            make_headers("127.0.0.1:8777", Some(&mac_cookie), None),
            AxPath("quit".into()),
            "{}".into(),
        )
        .await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);

        // 3. DNS rebinding Host -> 403
        let r = post_api(
            State(Arc::clone(&app)),
            ConnectInfo(local_addr),
            make_headers("evil.example:8777", Some(&mac_cookie), Some(&mac_tok)),
            AxPath("quit".into()),
            "{}".into(),
        )
        .await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);

        // 4. Remote phone with valid phone credentials -> 403 (Mac-only!)
        let r = post_api(
            State(Arc::clone(&app)),
            ConnectInfo(remote_addr),
            make_headers(&format!("{}:8777", phone_ip), Some(&phone_cookie), Some(&phone_tok)),
            AxPath("quit".into()),
            "{}".into(),
        )
        .await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        assert!(app.inner.lock().unwrap().phone_token.is_some());

        // 5. Valid local Mac request -> 200, revokes phone token, cancels bg jobs, notifies shutdown
        let prev_gen = app.inner.lock().unwrap().scan_gen;
        let waiter = app.shutdown_notify.notified();
        let r = post_api(
            State(Arc::clone(&app)),
            ConnectInfo(local_addr),
            make_headers("127.0.0.1:8777", Some(&mac_cookie), Some(&mac_tok)),
            AxPath("quit".into()),
            "{}".into(),
        )
        .await;
        assert_eq!(r.status(), StatusCode::OK);
        {
            let g = app.inner.lock().unwrap();
            assert!(g.phone_token.is_none());
            assert!(g.scan_gen > prev_gen);
        }
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("shutdown_notify should fire after /api/quit");
    }
}
