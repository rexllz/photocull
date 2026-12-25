use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::OnceLock;

use crate::db::home_dir;

pub const RESET: &str = "\x1b[0m";
pub const BOLD: &str = "\x1b[1m";
pub const DIM: &str = "\x1b[2m";
pub const UNDERLINE: &str = "\x1b[4m";
pub const RED: &str = "\x1b[31m";
pub const GREEN: &str = "\x1b[32m";
pub const YELLOW: &str = "\x1b[33m";
pub const BLUE: &str = "\x1b[34m";
pub const MAGENTA: &str = "\x1b[35m";
pub const CYAN: &str = "\x1b[36m";

pub fn use_color() -> bool {
    static COLOR: OnceLock<bool> = OnceLock::new();
    *COLOR.get_or_init(|| {
        std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
    })
}

pub fn paint(code: &str, text: &str) -> String {
    if use_color() {
        format!("{}{}{}", code, text, RESET)
    } else {
        text.to_string()
    }
}

pub fn short_path(p: &Path) -> String {
    let home = home_dir();
    if let Ok(rel) = p.strip_prefix(&home) {
        if rel.as_os_str().is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rel.display())
        }
    } else {
        p.display().to_string()
    }
}

pub fn fmt_size(bytes: i64) -> String {
    let n = bytes.max(0) as f64;
    if n >= 1e9 {
        format!("{:.2} GB", n / 1e9)
    } else if n >= 1e6 {
        format!("{:.1} MB", n / 1e6)
    } else {
        format!("{} KB", (n / 1e3).round().max(1.0) as i64)
    }
}

#[repr(C)]
struct Tm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    tm_gmtoff: isize,
    tm_zone: *const i8,
}

extern "C" {
    fn time(t: *mut isize) -> isize;
    fn localtime_r(timep: *const isize, result: *mut Tm) -> *mut Tm;
}

pub fn now_hms() -> String {
    unsafe {
        let mut now: isize = 0;
        time(&mut now);
        let mut tm = std::mem::zeroed::<Tm>();
        if !localtime_r(&now, &mut tm).is_null() {
            return format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec);
        }
    }
    "--:--:--".to_string()
}

pub fn rule() {
    println!("{}", paint(DIM, "────────────────────────────────────────────────────────"));
}

pub fn check_ok(label: &str, detail: &str) {
    println!(
        "  {}  {} {}",
        paint(GREEN, "✓"),
        paint(DIM, &format!("{:<13}", label)),
        detail
    );
}

pub fn check_warn(label: &str, detail: &str) {
    println!(
        "  {}  {} {}",
        paint(YELLOW, "!"),
        paint(DIM, &format!("{:<13}", label)),
        paint(YELLOW, detail)
    );
}

pub fn check_err(label: &str, detail: &str) {
    eprintln!(
        "  {}  {} {}",
        paint(RED, "✗"),
        paint(DIM, &format!("{:<13}", label)),
        paint(RED, detail)
    );
}

pub fn kv(label: &str, value: &str) {
    println!("     {} {}", paint(DIM, &format!("{:<13}", label)), value);
}

pub fn event(tag: &str, color: &str, msg: &str) {
    let ts = now_hms();
    let padded = format!("{:<5}", tag);
    println!(
        "{}  {}  {}",
        paint(DIM, &ts),
        paint(&format!("{}{}", BOLD, color), &padded),
        msg
    );
    let _ = std::io::stdout().flush();
}

pub fn event_err(tag: &str, msg: &str) {
    let ts = now_hms();
    let padded = format!("{:<5}", tag);
    eprintln!(
        "{}  {}  {}",
        paint(DIM, &ts),
        paint(&format!("{}{}", BOLD, RED), &padded),
        msg
    );
}
