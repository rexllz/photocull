mod bridge;
mod db;
mod grouping;
mod log;
mod model;
mod scanner;
mod server;

use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Command;
use std::time::Duration;

use clap::Parser;
use tokio::net::TcpListener;

use crate::server::{build_router, AppState};

#[derive(Parser)]
#[command(name = "photocull", about = "Fast Rust-powered photo & video culler for macOS")]
struct Cli {
    /// Optional folder to open straight away
    folder: Option<String>,
    /// Port for the local web page
    #[arg(long, default_value_t = 8777)]
    port: u16,
    /// Don't open the browser automatically
    #[arg(long)]
    no_open: bool,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let root = bridge::repo_root();
    let web_path = root.join("photocull").join("web").join("index.html");
    let cache_dir = db::cache_root();
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);

    println!();
    println!(
        "{} {}",
        log::paint(&format!("{}{}", log::BOLD, log::YELLOW), "photocull"),
        log::paint(log::DIM, &format!("v{} · Rust + Swift", env!("CARGO_PKG_VERSION")))
    );
    log::rule();

    if web_path.exists() {
        log::check_ok("Web UI", &log::short_path(&web_path));
    } else {
        log::check_err("Web UI", &format!("missing ({})", web_path.display()));
        std::process::exit(1);
    }

    match bridge::bridge_binary() {
        Some(bin) => log::check_ok(
            "Media bridge",
            &format!(
                "{} {}",
                bin.file_name().unwrap_or_default().to_string_lossy(),
                log::paint(log::DIM, &format!("({} CPU threads)", workers))
            ),
        ),
        None => log::check_warn(
            "Media bridge",
            "unavailable — install Xcode Command Line Tools (xcode-select --install)",
        ),
    }
    log::check_ok("Cache", &log::short_path(&cache_dir));

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), cli.port);
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(_) => {
            log::check_err(
                "Port",
                &format!("{} is already in use — pass --port <N>", cli.port),
            );
            std::process::exit(1);
        }
    };
    let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(cli.port);
    let app = AppState::new(actual_port);

    println!();
    {
        let g = app.inner.lock().unwrap();
        log::kv(
            "Bind",
            &format!(
                "127.0.0.1:{} {}",
                actual_port,
                log::paint(log::DIM, "(local only · phone Wi-Fi off)")
            ),
        );
        log::kv(
            "Photos",
            &format!("threshold {} · window {}s", g.threshold, g.window),
        );
        log::kv(
            "Videos",
            &format!("threshold {} · window {}s", g.video_threshold, g.video_window),
        );
        log::kv(
            "Browser",
            if cli.no_open {
                "auto-open off (--no-open)"
            } else {
                "auto-open on"
            },
        );
    }

    if let Some(folder) = &cli.folder {
        log::kv("Startup dir", folder);
        if let Some(err) = app.open_folder(folder, false) {
            log::check_err("Startup dir", &format!("{} ({})", err, folder));
            std::process::exit(1);
        }
    }

    let url = format!("http://127.0.0.1:{}/?k={}", actual_port, app.token());
    log::rule();
    println!(
        "  {}  {} {}",
        log::paint(&format!("{}{}", log::BOLD, log::CYAN), "➜"),
        log::paint(log::BOLD, &format!("{:<13}", "Local URL")),
        log::paint(&format!("{}{}", log::CYAN, log::UNDERLINE), &url)
    );
    println!(
        "     {}",
        log::paint(log::DIM, "Press Ctrl+C or click Quit in the page to stop.")
    );
    println!();
    let _ = std::io::stdout().flush();

    if !cli.no_open {
        let open_url = url.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            match Command::new("open").arg(&open_url).status() {
                Ok(st) if st.success() => log::event("OPEN", log::GREEN, "Opened Web UI in default browser"),
                _ => log::event_err("OPEN", "Could not open browser automatically — open Local URL above"),
            }
        });
    }

    let shutdown_app = std::sync::Arc::clone(&app);
    let router = build_router(app);
    if let Err(e) = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        tokio::select! {
            _ = shutdown_app.shutdown_notify.notified() => {
                log::event("QUIT", log::YELLOW, "Shutdown requested from Web UI — stopped");
            }
            _ = tokio::signal::ctrl_c() => {
                println!();
                log::event("QUIT", log::YELLOW, "Shutdown requested via Ctrl+C — stopped");
            }
        }
    })
    .await
    {
        log::event_err("ERR", &format!("Server error: {}", e));
        std::process::exit(1);
    }
    // Exit promptly even if background worker threads are mid-call.
    std::process::exit(0);
}
