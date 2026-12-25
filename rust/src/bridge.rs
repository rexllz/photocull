use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::OnceLock;

use serde_json::{json, Value};

use crate::db::{cache_root, sha1_hex};

static BRIDGE_BIN: OnceLock<Option<PathBuf>> = OnceLock::new();

pub fn repo_root() -> PathBuf {
    if let Ok(p) = std::env::var("PHOTOCULL_ROOT") {
        let pb = PathBuf::from(p);
        if pb.join("photocull").exists() {
            return pb;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc.join("photocull").join("web").join("index.html").exists() {
                return anc.to_path_buf();
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn bridge_binary() -> Option<PathBuf> {
    BRIDGE_BIN
        .get_or_init(|| {
            let src = repo_root().join("photocull").join("mediabridge.swift");
            let bytes = fs::read(&src).ok()?;
            let tag = &sha1_hex(&String::from_utf8_lossy(&bytes))[..10];
            let out = cache_root().join("bin").join(format!("mediabridge-{}", tag));
            if out.exists() {
                return Some(out);
            }
            if let Some(p) = out.parent() {
                let _ = fs::create_dir_all(p);
            }
            let status = Command::new("swiftc")
                .args(["-O", "-o"])
                .arg(&out)
                .arg(&src)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .ok()?;
            if status.success() && out.exists() {
                Some(out)
            } else {
                None
            }
        })
        .clone()
}

pub struct BridgeWorker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl BridgeWorker {
    pub fn spawn() -> Option<Self> {
        let bin = bridge_binary()?;
        let mut child = Command::new(bin)
            .arg("worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdin = child.stdin.take()?;
        let stdout = BufReader::new(child.stdout.take()?);
        Some(Self { child, stdin, stdout })
    }

    pub fn call(&mut self, req: &Value) -> Option<Value> {
        let mut line = serde_json::to_string(req).ok()?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).ok()?;
        self.stdin.flush().ok()?;
        let mut resp = String::new();
        let n = self.stdout.read_line(&mut resp).ok()?;
        if n == 0 {
            return None;
        }
        serde_json::from_str(&resp).ok()
    }
}

impl Drop for BridgeWorker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn trim_video(src: &str, dst: &str, keep_ranges: &[[f64; 2]]) -> Value {
    let Some(bin) = bridge_binary() else {
        return json!({"error": "Swift compiler is required to trim videos."});
    };
    let ranges_json = serde_json::to_string(keep_ranges).unwrap_or_else(|_| "[]".into());
    match Command::new(bin)
        .args(["trim", src, dst, &ranges_json])
        .output()
    {
        Ok(out) => serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| json!({"error": "Trim returned invalid output."})),
        Err(e) => json!({"error": format!("Trim failed: {}", e)}),
    }
}

pub fn make_preview(src: &str, dst: &str, max_px: i64, quality: i64) -> bool {
    if let Some(mut w) = BridgeWorker::spawn() {
        if let Some(res) = w.call(&json!({
            "op": "preview", "path": src, "dst": dst, "max_px": max_px, "quality": quality
        })) {
            return res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false)
                && Path::new(dst).exists();
        }
    }
    false
}

pub fn move_to_trash(paths: &[String]) -> (Vec<String>, HashMap<String, Option<String>>) {
    let mut failed = Vec::new();
    let mut moved: HashMap<String, Option<String>> = HashMap::new();
    let Some(bin) = bridge_binary() else {
        return (paths.to_vec(), moved);
    };
    for chunk in paths.chunks(200) {
        let out = Command::new(&bin)
            .arg("trash")
            .args(chunk)
            .output();
        let parsed: HashMap<String, Option<String>> = out
            .ok()
            .and_then(|o| serde_json::from_slice(&o.stdout).ok())
            .unwrap_or_default();
        for p in chunk {
            if let Some(Some(landed)) = parsed.get(p) {
                moved.insert(p.clone(), Some(landed.clone()));
            } else if Path::new(p).exists() {
                failed.push(p.clone());
            } else {
                moved.insert(p.clone(), None);
            }
        }
    }
    (failed, moved)
}

pub fn put_back(moved: &HashMap<String, Option<String>>) -> Vec<String> {
    let mut restored = Vec::new();
    for (orig, trashed_opt) in moved {
        let Some(trashed) = trashed_opt else { continue };
        if Path::new(orig).exists() || !Path::new(trashed).exists() {
            continue;
        }
        if fs::rename(trashed, orig).is_ok() {
            restored.push(orig.clone());
        }
    }
    restored
}

pub fn qr_png(text: &str) -> Option<Vec<u8>> {
    let bin = bridge_binary()?;
    let tmp = std::env::temp_dir().join(format!("photocull-qr-{}.png", rand::random::<u64>()));
    let status = Command::new(bin)
        .arg("qr")
        .arg(text)
        .arg(&tmp)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    let bytes = if status.success() { fs::read(&tmp).ok() } else { None };
    let _ = fs::remove_file(&tmp);
    bytes
}

pub fn pick_folder() -> Option<String> {
    let script = r#"
var app = Application.currentApplication();
app.includeStandardAdditions = true;
app.activate();
app.chooseFolder({withPrompt: "Choose the folder with your photos and videos"}).toString();
"#;
    let out = Command::new("osascript")
        .args(["-l", "JavaScript", "-e", script])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

pub fn lan_address() -> Option<String> {
    for iface in ["en0", "en1"] {
        if let Ok(out) = Command::new("ipconfig").args(["getifaddr", iface]).output() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("192.0.2.1:9").ok()?;
    let ip = sock.local_addr().ok()?.ip().to_string();
    if ip.starts_with("127.") { None } else { Some(ip) }
}
