use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug)]
pub struct FileRow {
    pub path: String,
    pub size: i64,
    pub mtime: f64,
    pub taken: f64,
    pub w: Option<i64>,
    pub h: Option<i64>,
    pub dhash: Option<String>,
    pub qhash: Option<String>,
    pub thumb: Option<String>,
    pub kind: String, // "image" | "video"
    pub color: Option<String>,
    pub quality: Option<String>,
    pub video_meta: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShotScore {
    pub overall: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tilt: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<i64>,
    pub exposure: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usable: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stability: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub junk: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct Shot {
    pub id: String,
    pub files: Vec<FileRow>,
    pub rep: FileRow,
    pub name: String,
    pub folder: String,
    pub video: bool,
    pub has_raw: bool,
    pub pixels: i64,
    pub size: i64,
    pub taken: f64,
    pub dhash: Option<[u64; 4]>,
    pub color: Option<[u8; 48]>,
    pub sig: Option<(i64, String)>,
    pub copy_name: bool,
    pub quality: Option<Value>,
    pub video_meta: Option<Value>,
    pub keyframes: Vec<([u64; 4], [u8; 48])>,
    pub duration: f64,
    pub identical: bool,
    pub suggest_trash: bool,
    pub score: Option<ShotScore>,
}

#[derive(Clone, Debug)]
pub struct Group {
    pub id: usize,
    pub kind: String, // "exact" | "similar"
    pub taken: f64,
    pub shots: Vec<Shot>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ShotDto {
    pub id: String,
    pub name: String,
    pub folder: String,
    pub video: bool,
    pub raw: bool,
    pub size: i64,
    pub w: Option<i64>,
    pub h: Option<i64>,
    pub taken: f64,
    pub files: usize,
    pub original: i64,
    pub identical: bool,
    pub suggest: bool,
    pub thumb: bool,
    pub score: Option<ShotScore>,
    pub skipped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vmeta: Option<Value>,
}

#[derive(Clone, Debug, Serialize)]
pub struct GroupDto {
    pub id: usize,
    pub kind: String,
    pub taken: f64,
    pub shots: Vec<ShotDto>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PayloadDto {
    pub groups: Vec<GroupDto>,
    pub singles: Vec<ShotDto>,
    pub video_groups: Vec<GroupDto>,
    pub video_singles: Vec<ShotDto>,
    pub videos: Vec<ShotDto>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StateDto {
    pub status: String,
    pub root: Option<String>,
    pub error: Option<String>,
    pub done: usize,
    pub total: usize,
    pub phase: String,
    pub bg_done: usize,
    pub bg_total: usize,
    pub bg_phase: String,
    pub bg_ver: u64,
    pub files: usize,
    pub unreadable: usize,
    pub threshold: i32,
    pub window: i32,
    pub video_threshold: i32,
    pub video_window: i32,
    pub photos: usize,
    pub videos: usize,
    pub video_groups: usize,
    pub needs_trim: usize,
    pub junk_videos: usize,
    pub phone: bool,
    pub phone_connected: bool,
    pub phone_sent: Vec<String>,
    pub skipped: usize,
    pub video_skipped: usize,
    pub recent: Vec<String>,
    pub remote: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone_url: Option<String>,
}

#[derive(Clone, Debug)]
pub struct InboxItem {
    pub seq: u64,
    pub ids: Vec<String>,
    pub delivered: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct InboxFileDto {
    pub id: String,
    pub name: String,
    pub bytes: i64,
    pub video: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct InboxItemDto {
    pub seq: u64,
    pub ids: Vec<String>,
    pub names: Vec<String>,
    pub files: Vec<InboxFileDto>,
    pub bytes: i64,
    pub video: bool,
}
