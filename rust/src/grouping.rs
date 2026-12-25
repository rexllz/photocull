use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::db::sha1_hex;
use crate::model::{FileRow, Group, Shot, ShotScore};

const BANDS: usize = 16;
const MAX_BUCKET: usize = 400;
const NEAR_BITS: u32 = 12;
const NEAR_COLOR: f64 = 8.0;

const W_FOCUS: f64 = 0.40;
const W_LEVEL: f64 = 0.35;
const W_EXPOSURE: f64 = 0.25;
const MIN_LINE: f64 = 0.45;
const MAX_TILT: f64 = 7.5;

const VW_USABLE: f64 = 0.35;
const VW_STABILITY: f64 = 0.25;
const VW_FOCUS: f64 = 0.20;
const VW_EXPOSURE: f64 = 0.20;
const NEAR_VIDEO_BITS: u32 = 14;
const NEAR_VIDEO_COLOR: f64 = 9.0;

fn copy_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)( copy( \d+)?|\(\d+\)|-\d+)$").unwrap())
}

pub fn is_raw_ext(ext: &str) -> bool {
    matches!(ext, ".nef" | ".nrw")
}

pub fn is_jpeg_ext(ext: &str) -> bool {
    matches!(ext, ".jpg" | ".jpeg")
}

pub fn parse_dhash(hex_str: &str) -> Option<[u64; 4]> {
    if hex_str.len() != 64 {
        return None;
    }
    Some([
        u64::from_str_radix(&hex_str[0..16], 16).ok()?,
        u64::from_str_radix(&hex_str[16..32], 16).ok()?,
        u64::from_str_radix(&hex_str[32..48], 16).ok()?,
        u64::from_str_radix(&hex_str[48..64], 16).ok()?,
    ])
}

pub fn parse_color(hex_str: &str) -> Option<[u8; 48]> {
    let bytes = hex::decode(hex_str).ok()?;
    bytes.try_into().ok()
}

#[inline]
pub fn hamming(a: &[u64; 4], b: &[u64; 4]) -> u32 {
    (a[0] ^ b[0]).count_ones()
        + (a[1] ^ b[1]).count_ones()
        + (a[2] ^ b[2]).count_ones()
        + (a[3] ^ b[3]).count_ones()
}

#[inline]
pub fn color_distance(a: &[u8; 48], b: &[u8; 48]) -> f64 {
    let mut sum: u32 = 0;
    for i in 0..48 {
        sum += a[i].abs_diff(b[i]) as u32;
    }
    sum as f64 / 48.0
}

#[inline]
fn band_key(h: &[u64; 4], band: usize) -> u16 {
    // Match Python: (dhash >> (16 * band)) & 0xFFFF where dhash[3] is least-significant 64 bits
    let word = 3 - (band / 4);
    let shift = (band % 4) * 16;
    ((h[word] >> shift) & 0xFFFF) as u16
}

pub fn build_shots(rows: &[FileRow]) -> Vec<Shot> {
    let mut buckets: HashMap<(String, String), Vec<FileRow>> = HashMap::new();
    for r in rows {
        let p = Path::new(&r.path);
        let folder = p.parent().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        let stem = p
            .file_stem()
            .map(|x| x.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        buckets.entry((folder, stem)).or_default().push(r.clone());
    }
    let mut shots = Vec::with_capacity(rows.len());
    for files in buckets.into_values() {
        let exts: HashSet<String> = files
            .iter()
            .map(|f| {
                Path::new(&f.path)
                    .extension()
                    .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                    .unwrap_or_default()
            })
            .collect();
        let has_raw = exts.iter().any(|e| is_raw_ext(e));
        let all_raw_or_jpg = exts.iter().all(|e| is_raw_ext(e) || is_jpeg_ext(e));
        if files.len() > 1 && has_raw && all_raw_or_jpg {
            shots.push(make_shot(files));
        } else {
            for f in files {
                shots.push(make_shot(vec![f]));
            }
        }
    }
    shots
}

fn file_ext_lower(path: &str) -> String {
    Path::new(path)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default()
}

fn make_shot(mut files: Vec<FileRow>) -> Shot {
    files.sort_by(|a, b| {
        let ra = is_raw_ext(&file_ext_lower(&a.path));
        let rb = is_raw_ext(&file_ext_lower(&b.path));
        ra.cmp(&rb).then_with(|| a.path.cmp(&b.path))
    });
    let rep = files[0].clone();
    let p = Path::new(&rep.path);
    let name = p.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
    let stem = p.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
    let folder = p.parent().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
    let id = sha1_hex(&rep.path)[..12].to_string();
    let has_raw = files.iter().any(|f| is_raw_ext(&file_ext_lower(&f.path)));
    let pixels = files
        .iter()
        .map(|f| f.w.unwrap_or(0) * f.h.unwrap_or(0))
        .max()
        .unwrap_or(0);
    let size: i64 = files.iter().map(|f| f.size).sum();
    let dhash = rep.dhash.as_deref().and_then(parse_dhash);
    let color = rep.color.as_deref().and_then(parse_color);
    let (dhash, color) = if dhash.is_some() && color.is_some() {
        (dhash, color)
    } else {
        (None, None)
    };
    let sig = rep.qhash.clone().map(|q| (rep.size, q));
    let quality = rep.quality.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok());
    let video_meta = rep
        .video_meta
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let mut keyframes = Vec::new();
    let mut duration = 0.0;
    if let Some(vm) = &video_meta {
        duration = vm.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if let Some(arr) = vm.get("keyframes").and_then(|v| v.as_array()) {
            for kf in arr {
                if let (Some(dh), Some(co)) = (
                    kf.get("dhash").and_then(|v| v.as_str()).and_then(parse_dhash),
                    kf.get("color").and_then(|v| v.as_str()).and_then(parse_color),
                ) {
                    keyframes.push((dh, co));
                }
            }
        }
    }
    Shot {
        id,
        files,
        video: rep.kind == "video",
        taken: rep.taken,
        rep,
        name,
        folder,
        has_raw,
        pixels,
        size,
        dhash,
        color,
        sig,
        copy_name: copy_name_re().is_match(&stem),
        quality,
        video_meta,
        keyframes,
        duration,
        identical: false,
        suggest_trash: false,
        score: None,
    }
}

struct UnionFind {
    parent: Vec<usize>,
}
impl UnionFind {
    fn new(n: usize) -> Self {
        Self { parent: (0..n).collect() }
    }
    fn find(&mut self, mut i: usize) -> usize {
        while self.parent[i] != i {
            self.parent[i] = self.parent[self.parent[i]];
            i = self.parent[i];
        }
        i
    }
    fn join(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        self.parent[ra] = rb;
    }
}

// ---- Photo scoring & grouping ---------------------------------------------

fn tilt_of(q: &Value) -> Option<f64> {
    let rl = q.get("roll_length").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let roll = q.get("roll").and_then(|v| v.as_f64()).unwrap_or(0.0).abs();
    if rl >= MIN_LINE && roll < MAX_TILT { Some(roll) } else { None }
}

fn level_score(tilt: Option<f64>) -> Option<f64> {
    tilt.map(|t| (100.0 * (1.0 - (t - 0.5) / 5.5)).clamp(0.0, 100.0))
}

fn exposure_of(q: &Value) -> (f64, Option<String>) {
    let blown = q.get("blown").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let crushed = q.get("crushed").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let mean = q.get("mean").and_then(|v| v.as_f64()).unwrap_or(128.0);
    let score = (100.0
        - 250.0 * (blown - 0.05).max(0.0)
        - 150.0 * (crushed - 0.30).max(0.0)
        - 2.5 * (45.0 - mean).max(0.0)
        - 2.5 * (mean - 215.0).max(0.0))
    .max(0.0);
    let flag = if blown > 0.25 || mean > 225.0 {
        Some("over".to_string())
    } else if mean < 25.0 || crushed > 0.6 {
        Some("under".to_string())
    } else {
        None
    };
    (score, flag)
}

pub fn assess_photo_alone(s: &Shot) -> Option<ShotScore> {
    let q = s.quality.as_ref()?;
    let tilt = tilt_of(q);
    let (exp, flag) = exposure_of(q);
    let lvl = level_score(tilt);
    Some(ShotScore {
        overall: None,
        focus: None,
        tilt: tilt.map(|t| (t * 10.0).round() / 10.0),
        level: lvl.map(|l| l.round() as i64),
        exposure: exp.round() as i64,
        flag,
        usable: None,
        stability: None,
        junk: None,
    })
}

fn assess_photo_group(members: &mut [Shot]) {
    let scored_idx: Vec<usize> = members
        .iter()
        .enumerate()
        .filter(|(_, s)| s.quality.is_some())
        .map(|(i, _)| i)
        .collect();
    for s in members.iter_mut() {
        s.score = None;
    }
    if scored_idx.is_empty() {
        return;
    }
    let subjects: HashSet<String> = scored_idx
        .iter()
        .map(|&i| {
            members[i]
                .quality
                .as_ref()
                .and_then(|q| q.get("subject"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        })
        .collect();
    let key = if subjects.len() == 1 { "sharp" } else { "sharp_top" };
    let best_sharp = scored_idx
        .iter()
        .map(|&i| {
            members[i]
                .quality
                .as_ref()
                .and_then(|q| q.get(key))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
        })
        .fold(0.0_f64, f64::max);
    let best_sharp = if best_sharp > 0.0 { best_sharp } else { 1.0 };

    let faces: Vec<Option<f64>> = scored_idx
        .iter()
        .map(|&i| {
            members[i]
                .quality
                .as_ref()
                .and_then(|q| q.get("face_quality"))
                .and_then(|v| v.as_f64())
        })
        .collect();
    let best_face = if faces.iter().all(|f| f.is_some()) {
        faces.iter().flatten().copied().fold(0.0_f64, f64::max)
    } else {
        0.0
    };

    for &i in &scored_idx {
        let q = members[i].quality.as_ref().unwrap();
        let sharp = q.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);
        let mut focus = 100.0 * (sharp / best_sharp).max(0.0).sqrt();
        if best_face > 0.0 {
            if let Some(fq) = q.get("face_quality").and_then(|v| v.as_f64()) {
                focus = 0.6 * focus + 0.4 * 100.0 * fq / best_face;
            }
        }
        let mut base = assess_photo_alone(&members[i]).unwrap();
        let mut num = W_FOCUS * focus + W_EXPOSURE * (base.exposure as f64);
        let mut den = W_FOCUS + W_EXPOSURE;
        if let Some(lvl) = base.level {
            num += W_LEVEL * (lvl as f64);
            den += W_LEVEL;
        }
        base.overall = Some((num / den).round() as i64);
        base.focus = Some(focus.round() as i64);
        members[i].score = Some(base);
    }
}

fn rank_photo(s: &Shot) -> (bool, i64, bool, i64, i64, bool, usize, String) {
    let bad_exp = s.score.as_ref().and_then(|sc| sc.flag.as_ref()).is_some();
    let overall = s.score.as_ref().and_then(|sc| sc.overall).unwrap_or(-1);
    (
        bad_exp,
        -overall,
        !s.has_raw,
        -s.pixels,
        -s.size,
        s.copy_name,
        s.rep.path.len(),
        s.rep.path.clone(),
    )
}

fn same_scene(a: &Shot, b: &Shot, looseness: f64) -> bool {
    if a.video != b.video {
        return false;
    }
    let (Some(da), Some(db), Some(ca), Some(cb)) = (&a.dhash, &b.dhash, &a.color, &b.color) else {
        return false;
    };
    let col = color_distance(ca, cb);
    if col <= 1.6 * looseness {
        return true;
    }
    col <= 10.0 + 3.0 * looseness && (hamming(da, db) as f64) <= 6.0 * looseness
}

pub fn group_photos(shots: Vec<Shot>, threshold: i32, window: i32) -> Vec<Group> {
    let n = shots.len();
    let mut u = UnionFind::new(n);

    // 1. Exact content duplicates
    let mut by_sig: HashMap<(i64, String), Vec<usize>> = HashMap::new();
    for (i, s) in shots.iter().enumerate() {
        if let Some(sig) = &s.sig {
            by_sig.entry(sig.clone()).or_default().push(i);
        }
    }
    for same in by_sig.values() {
        for &i in &same[1..] {
            u.join(same[0], i);
        }
    }

    let hashed: Vec<usize> = shots
        .iter()
        .enumerate()
        .filter(|(_, s)| s.dhash.is_some() && s.color.is_some())
        .map(|(i, _)| i)
        .collect();

    // 2. Near-identical copies at any time (16-band LSH)
    for band in 0..BANDS {
        let mut buckets: HashMap<(bool, u16), Vec<usize>> = HashMap::new();
        for &i in &hashed {
            let k = (shots[i].video, band_key(shots[i].dhash.as_ref().unwrap(), band));
            buckets.entry(k).or_default().push(i);
        }
        for members in buckets.values() {
            if members.len() > MAX_BUCKET {
                continue;
            }
            for x in 0..members.len() {
                for y in (x + 1)..members.len() {
                    let a = &shots[members[x]];
                    let b = &shots[members[y]];
                    if a.video == b.video
                        && hamming(a.dhash.as_ref().unwrap(), b.dhash.as_ref().unwrap()) <= NEAR_BITS
                        && color_distance(a.color.as_ref().unwrap(), b.color.as_ref().unwrap()) <= NEAR_COLOR
                    {
                        u.join(members[x], members[y]);
                    }
                }
            }
        }
    }

    // 3. Similar bursts within time window (no drift chaining)
    let mut ordered = hashed;
    ordered.sort_by(|&a, &b| shots[a].taken.total_cmp(&shots[b].taken));
    let mut runs: Vec<Vec<usize>> = Vec::new();
    let thresh = threshold as f64;
    let win = window as f64;
    for i in ordered {
        let shot = &shots[i];
        runs.retain(|r| shot.taken - shots[*r.last().unwrap()].taken <= win);
        let mut best: Option<(f64, usize)> = None;
        for (ri, run) in runs.iter().enumerate() {
            let last = &shots[*run.last().unwrap()];
            let first = &shots[run[0]];
            if same_scene(shot, last, thresh) && same_scene(shot, first, thresh) {
                let d = color_distance(shot.color.as_ref().unwrap(), last.color.as_ref().unwrap());
                if best.is_none() || d < best.unwrap().0 {
                    best = Some((d, ri));
                }
            }
        }
        if let Some((_, ri)) = best {
            let anchor = runs[ri][0];
            runs[ri].push(i);
            u.join(anchor, i);
        } else {
            runs.push(vec![i]);
        }
    }

    let mut comps: HashMap<usize, Vec<Shot>> = HashMap::new();
    for (i, s) in shots.into_iter().enumerate() {
        comps.entry(u.find(i)).or_default().push(s);
    }

    let mut groups = Vec::new();
    for mut members in comps.into_values() {
        if members.len() < 2 {
            continue;
        }
        assess_photo_group(&mut members);
        members.sort_by_key(rank_photo);
        let sigs: HashSet<Option<(i64, String)>> = members.iter().map(|s| s.sig.clone()).collect();
        let exact = sigs.len() == 1 && !sigs.contains(&None);
        let mut sig_counts: HashMap<(i64, String), usize> = HashMap::new();
        for s in &members {
            if let Some(sig) = &s.sig {
                *sig_counts.entry(sig.clone()).or_insert(0) += 1;
            }
        }
        let mut kept: HashSet<(i64, String)> = HashSet::new();
        for s in &mut members {
            s.identical = s.sig.as_ref().map(|sig| sig_counts.get(sig).copied().unwrap_or(0) > 1).unwrap_or(false);
            s.suggest_trash = s.sig.as_ref().map(|sig| kept.contains(sig)).unwrap_or(false);
            if let Some(sig) = &s.sig {
                kept.insert(sig.clone());
            }
        }
        let taken = members.iter().map(|s| s.taken).fold(f64::INFINITY, f64::min);
        groups.push(Group {
            id: 0,
            kind: if exact { "exact".into() } else { "similar".into() },
            taken,
            shots: members,
        });
    }
    groups.sort_by(|a, b| (a.kind != "exact").cmp(&(b.kind != "exact")).then_with(|| a.taken.total_cmp(&b.taken)));
    for (n, g) in groups.iter_mut().enumerate() {
        g.id = n;
    }
    groups
}

// ---- Video scoring & grouping ---------------------------------------------

fn keyframe_distance(a: &Shot, b: &Shot) -> Option<(u32, f64)> {
    if a.keyframes.is_empty() || b.keyframes.is_empty() {
        return None;
    }
    let mut best: Option<(f64, u32, f64)> = None;
    for (da, ca) in &a.keyframes {
        for (db, cb) in &b.keyframes {
            let bits = hamming(da, db);
            let col = color_distance(ca, cb);
            let sc = col + (bits as f64) * 0.4;
            if best.is_none() || sc < best.unwrap().0 {
                best = Some((sc, bits, col));
            }
        }
    }
    best.map(|(_, b, c)| (b, c))
}

fn near_identical_videos(a: &Shot, b: &Shot) -> bool {
    if a.duration > 0.0 && b.duration > 0.0 {
        let hi = a.duration.max(b.duration);
        let lo = a.duration.min(b.duration);
        if hi - lo > (hi * 0.15).max(1.5) {
            return false;
        }
    }
    keyframe_distance(a, b)
        .map(|(bits, col)| bits <= NEAR_VIDEO_BITS && col <= NEAR_VIDEO_COLOR)
        .unwrap_or(false)
}

fn same_video_scene(a: &Shot, b: &Shot, looseness: f64) -> bool {
    let Some((bits, col)) = keyframe_distance(a, b) else {
        return false;
    };
    if col <= 1.9 * looseness {
        return true;
    }
    col <= 12.0 + 3.2 * looseness && (bits as f64) <= 6.5 * looseness
}

pub fn assess_video_alone(s: &Shot) -> Option<ShotScore> {
    let vm = s.video_meta.as_ref()?;
    let usable = (vm.get("usable_ratio").and_then(|v| v.as_f64()).unwrap_or(1.0).clamp(0.0, 1.0) * 100.0).round() as i64;
    let stability = vm.get("stability").and_then(|v| v.as_f64()).unwrap_or(100.0).clamp(0.0, 100.0).round() as i64;
    let exposure = vm.get("exposure").and_then(|v| v.as_f64()).unwrap_or(100.0).clamp(0.0, 100.0).round() as i64;
    let sharp = vm.get("sharp").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let focus = if sharp > 0.0 {
        (100.0 * (sharp / 500.0).max(0.0).sqrt()).min(100.0).round() as i64
    } else {
        50
    };
    let overall = (VW_USABLE * usable as f64
        + VW_STABILITY * stability as f64
        + VW_FOCUS * focus as f64
        + VW_EXPOSURE * exposure as f64)
        .round() as i64;
    Some(ShotScore {
        overall: Some(overall),
        focus: Some(focus),
        tilt: None,
        level: None,
        exposure,
        flag: None,
        usable: Some(usable),
        stability: Some(stability),
        junk: Some(vm.get("junk_clip").and_then(|v| v.as_bool()).unwrap_or(false)),
    })
}

fn assess_video_group(members: &mut [Shot]) {
    let scored: Vec<usize> = members
        .iter()
        .enumerate()
        .filter(|(_, s)| s.video_meta.is_some())
        .map(|(i, _)| i)
        .collect();
    for s in members.iter_mut() {
        s.score = None;
    }
    if scored.is_empty() {
        return;
    }
    let best_sharp = scored
        .iter()
        .map(|&i| {
            members[i]
                .video_meta
                .as_ref()
                .and_then(|vm| vm.get("sharp"))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
        })
        .fold(0.0_f64, f64::max);
    let best_sharp = if best_sharp > 0.0 { best_sharp } else { 1.0 };

    for &i in &scored {
        let vm = members[i].video_meta.as_ref().unwrap();
        let usable = (vm.get("usable_ratio").and_then(|v| v.as_f64()).unwrap_or(1.0).clamp(0.0, 1.0) * 100.0).round() as i64;
        let stability = vm.get("stability").and_then(|v| v.as_f64()).unwrap_or(100.0).clamp(0.0, 100.0).round() as i64;
        let exposure = vm.get("exposure").and_then(|v| v.as_f64()).unwrap_or(100.0).clamp(0.0, 100.0).round() as i64;
        let sharp = vm.get("sharp").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let focus = (100.0 * (sharp / best_sharp).max(0.0).sqrt()).round() as i64;
        let overall = (VW_USABLE * usable as f64
            + VW_STABILITY * stability as f64
            + VW_FOCUS * focus as f64
            + VW_EXPOSURE * exposure as f64)
            .round() as i64;
        members[i].score = Some(ShotScore {
            overall: Some(overall),
            focus: Some(focus),
            tilt: None,
            level: None,
            exposure,
            flag: None,
            usable: Some(usable),
            stability: Some(stability),
            junk: Some(vm.get("junk_clip").and_then(|v| v.as_bool()).unwrap_or(false)),
        });
    }
}

fn rank_video(s: &Shot) -> (bool, i64, i64, i64, bool, usize, String) {
    let junk = s
        .video_meta
        .as_ref()
        .and_then(|vm| vm.get("junk_clip"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let overall = s.score.as_ref().and_then(|sc| sc.overall).unwrap_or(-1);
    let usable_ratio = s
        .video_meta
        .as_ref()
        .and_then(|vm| vm.get("usable_ratio"))
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0);
    let usable_ds = (s.duration * usable_ratio * 10.0).round() as i64;
    (
        junk,
        -overall,
        -s.pixels,
        -usable_ds,
        s.copy_name,
        s.rep.path.len(),
        s.rep.path.clone(),
    )
}

pub fn group_videos(videos: Vec<Shot>, threshold: i32, window: i32) -> Vec<Group> {
    let n = videos.len();
    let mut u = UnionFind::new(n);

    // 1. Byte-identical videos
    let mut by_sig: HashMap<(i64, String), Vec<usize>> = HashMap::new();
    for (i, s) in videos.iter().enumerate() {
        if let Some(sig) = &s.sig {
            by_sig.entry(sig.clone()).or_default().push(i);
        }
    }
    for same in by_sig.values() {
        for &i in &same[1..] {
            u.join(same[0], i);
        }
    }

    let with_kf: Vec<usize> = videos
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.keyframes.is_empty())
        .map(|(i, _)| i)
        .collect();

    // 2. Near-identical copies at any time
    if with_kf.len() <= 800 {
        for a in 0..with_kf.len() {
            let i = with_kf[a];
            for b in (a + 1)..with_kf.len() {
                let j = with_kf[b];
                if u.find(i) != u.find(j) && near_identical_videos(&videos[i], &videos[j]) {
                    u.join(i, j);
                }
            }
        }
    }

    // 3. Similar takes within retake window
    let mut ordered = with_kf;
    ordered.sort_by(|&a, &b| videos[a].taken.total_cmp(&videos[b].taken));
    let mut runs: Vec<Vec<usize>> = Vec::new();
    let thresh = threshold as f64;
    let win = window as f64;
    for i in ordered {
        let shot = &videos[i];
        runs.retain(|r| shot.taken - videos[*r.last().unwrap()].taken <= win);
        let mut best: Option<(f64, usize)> = None;
        for (ri, run) in runs.iter().enumerate() {
            let last = &videos[*run.last().unwrap()];
            let first = &videos[run[0]];
            if same_video_scene(shot, last, thresh) && same_video_scene(shot, first, thresh) {
                let d = keyframe_distance(shot, last).map(|(_, c)| c).unwrap_or(999.0);
                if best.is_none() || d < best.unwrap().0 {
                    best = Some((d, ri));
                }
            }
        }
        if let Some((_, ri)) = best {
            let anchor = runs[ri][0];
            runs[ri].push(i);
            u.join(anchor, i);
        } else {
            runs.push(vec![i]);
        }
    }

    let mut comps: HashMap<usize, Vec<Shot>> = HashMap::new();
    for (i, s) in videos.into_iter().enumerate() {
        comps.entry(u.find(i)).or_default().push(s);
    }

    let mut groups = Vec::new();
    for mut members in comps.into_values() {
        if members.len() < 2 {
            continue;
        }
        assess_video_group(&mut members);
        members.sort_by_key(rank_video);
        let sigs: HashSet<Option<(i64, String)>> = members.iter().map(|s| s.sig.clone()).collect();
        let exact = sigs.len() == 1 && !sigs.contains(&None);
        let mut sig_counts: HashMap<(i64, String), usize> = HashMap::new();
        for s in &members {
            if let Some(sig) = &s.sig {
                *sig_counts.entry(sig.clone()).or_insert(0) += 1;
            }
        }
        let mut kept: HashSet<(i64, String)> = HashSet::new();
        for s in &mut members {
            s.identical = s.sig.as_ref().map(|sig| sig_counts.get(sig).copied().unwrap_or(0) > 1).unwrap_or(false);
            s.suggest_trash = s.sig.as_ref().map(|sig| kept.contains(sig)).unwrap_or(false);
            if let Some(sig) = &s.sig {
                kept.insert(sig.clone());
            }
        }
        let taken = members.iter().map(|s| s.taken).fold(f64::INFINITY, f64::min);
        groups.push(Group {
            id: 0,
            kind: if exact { "exact".into() } else { "similar".into() },
            taken,
            shots: members,
        });
    }
    groups.sort_by(|a, b| (a.kind != "exact").cmp(&(b.kind != "exact")).then_with(|| a.taken.total_cmp(&b.taken)));
    for (n, g) in groups.iter_mut().enumerate() {
        g.id = n;
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mk_row(path: &str, dhash: &str, color: u8, taken: f64, size: i64, qhash: Option<&str>, kind: &str, vmeta: Option<Value>) -> FileRow {
        FileRow {
            path: path.into(),
            size,
            mtime: taken,
            taken,
            w: Some(4000),
            h: Some(3000),
            dhash: Some(dhash.into()),
            qhash: qhash.map(String::from),
            thumb: None,
            kind: kind.into(),
            color: Some(format!("{:02x}", color).repeat(48)),
            quality: None,
            video_meta: vmeta.map(|v| v.to_string()),
        }
    }

    #[test]
    fn test_hamming_and_exact_grouping() {
        let a = "0f".repeat(32);
        let b = "f0".repeat(32);
        let ha = parse_dhash(&a).unwrap();
        let hb = parse_dhash(&b).unwrap();
        assert_eq!(hamming(&ha, &hb), 256);

        let rows = vec![
            mk_row("/p/1.JPG", &a, 100, 10.0, 5000, Some("same"), "image", None),
            mk_row("/p/1 copy.JPG", &a, 100, 20.0, 5000, Some("same"), "image", None),
            mk_row("/p/2.JPG", &b, 220, 5000.0, 4000, None, "image", None),
        ];
        let shots = build_shots(&rows);
        let groups = group_photos(shots, 10, 30);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].kind, "exact");
        assert_eq!(groups[0].shots[0].name, "1.JPG");
        assert!(!groups[0].shots[0].suggest_trash);
        assert!(groups[0].shots[1].suggest_trash);
    }

    #[test]
    fn test_raw_jpeg_pairing() {
        let a = "0f".repeat(32);
        let rows = vec![
            mk_row("/p/DSC_1.NEF", &a, 100, 10.0, 25000, None, "image", None),
            mk_row("/p/DSC_1.JPG", &a, 100, 10.0, 5000, None, "image", None),
        ];
        let shots = build_shots(&rows);
        assert_eq!(shots.len(), 1);
        assert!(shots[0].has_raw);
        assert_eq!(shots[0].name, "DSC_1.JPG");
        assert_eq!(shots[0].files.len(), 2);
    }

    #[test]
    fn test_video_grouping_ranks_usable_over_junk() {
        let a = "0f".repeat(32);
        let kf = json!([{"t": 1.0, "dhash": a, "color": "64".repeat(48)}]);
        let vm_junk = json!({"v": 1, "duration": 1.5, "usable_ratio": 0.1, "junk_clip": true,
                             "sharp": 400.0, "exposure": 90, "stability": 40, "keyframes": kf});
        let vm_good = json!({"v": 1, "duration": 12.0, "usable_ratio": 0.9, "junk_clip": false,
                             "sharp": 500.0, "exposure": 95, "stability": 92, "keyframes": kf});
        let rows = vec![
            mk_row("/v/1.MOV", &a, 100, 10.0, 2000, None, "video", Some(vm_junk)),
            mk_row("/v/2.MOV", &a, 100, 40.0, 9000, None, "video", Some(vm_good)),
        ];
        let shots = build_shots(&rows);
        let groups = group_videos(shots, 10, 120);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].shots[0].name, "2.MOV");
        assert_eq!(groups[0].shots[1].name, "1.MOV");
    }

    #[test]
    fn test_drift_does_not_chain_unrelated_bursts() {
        let a = "0f".repeat(32);
        let b = "f0".repeat(32);
        let colors = [100u8, 112, 124, 136, 148];
        let rows: Vec<FileRow> = colors
            .iter()
            .enumerate()
            .map(|(i, &c)| {
                let h = if i % 2 == 1 { &b } else { &a };
                mk_row(&format!("/a/{}.JPG", i), h, c, i as f64, 1000 + i as i64, None, "image", None)
            })
            .collect();
        let groups = group_photos(build_shots(&rows), 10, 30);
        assert!(!groups.is_empty());
        assert!(groups.iter().all(|g| g.shots.len() < 5));
    }

    #[test]
    fn test_overexposed_photo_never_ranked_best() {
        let a = "0f".repeat(32);
        let mut r1 = mk_row("/a/over.JPG", &a, 100, 1.0, 1000, None, "image", None);
        r1.quality = Some(json!({"v": 1, "sharp": 5000.0, "sharp_top": 5000.0, "subject": "salient",
                                 "roll": 0.0, "roll_length": 0.9, "blown": 0.4, "crushed": 0.0, "mean": 230.0}).to_string());
        let mut r2 = mk_row("/a/good.JPG", &a, 100, 2.0, 1000, None, "image", None);
        r2.quality = Some(json!({"v": 1, "sharp": 500.0, "sharp_top": 500.0, "subject": "salient",
                                 "roll": 0.2, "roll_length": 0.9, "blown": 0.0, "crushed": 0.0, "mean": 120.0}).to_string());
        let groups = group_photos(build_shots(&[r1, r2]), 10, 30);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].shots[0].name, "good.JPG");
        assert_eq!(groups[0].shots[1].score.as_ref().unwrap().flag.as_deref(), Some("over"));
    }

    #[test]
    fn test_photo_and_video_never_group_together() {
        let a = "0f".repeat(32);
        let rows = vec![
            mk_row("/a/1.JPG", &a, 100, 1.0, 1000, None, "image", None),
            mk_row("/a/2.MOV", &a, 100, 2.0, 1000, None, "video", None),
        ];
        assert!(group_photos(build_shots(&rows), 10, 30).is_empty());
    }
}
