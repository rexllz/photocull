mod bridge;
mod db;
mod grouping;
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

    println!("photocull v{} (Rust)", env!("CARGO_PKG_VERSION"));
    if web_path.exists() {
        println!("  [check] Web UI:        OK ({})", web_path.display());
    } else {
        eprintln!("  [check] Web UI:        MISSING ({})", web_path.display());
        std::process::exit(1);
    }
    match bridge::bridge_binary() {
        Some(bin) => println!("  [check] Media bridge:  OK ({})", bin.file_name().unwrap_or_default().to_string_lossy()),
        None => println!("  [check] Media bridge:  UNAVAILABLE (install Xcode Command Line Tools: xcode-select --install)"),
    }
    println!("  [check] Cache dir:     {}", cache_dir.display());
    println!("  [check] CPU threads:   {}", workers);

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), cli.port);
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(_) => {
            eprintln!("  [error] Port {} is in use; pass --port with another number.", cli.port);
            std::process::exit(1);
        }
    };
    let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(cli.port);
    let app = AppState::new(actual_port);

    {
        let g = app.inner.lock().unwrap();
        println!(
            "  [config] Bind:         127.0.0.1:{} (local only; phone Wi-Fi off by default)",
            actual_port
        );
        println!(
            "  [config] Photo rules:  threshold={}, window={}s | Video rules: threshold={}, window={}s",
            g.threshold, g.window, g.video_threshold, g.video_window
        );
        println!(
            "  [config] Auto-open:    {}",
            if cli.no_open { "off (--no-open)" } else { "on" }
        );
    }

    if let Some(folder) = &cli.folder {
        println!("  [config] Startup dir:  {}", folder);
        if let Some(err) = app.open_folder(folder, false) {
            eprintln!("  [error] {} ({})", err, folder);
            std::process::exit(1);
        }
    }

    let url = format!("http://127.0.0.1:{}/?k={}", actual_port, app.token());
    println!("  [ready]  Local URL:    {}", url);
    println!("  [info]   Press Ctrl+C or click Quit in the page to stop.");
    let _ = std::io::stdout().flush();

    if !cli.no_open {
        let open_url = url.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            match Command::new("open").arg(&open_url).status() {
                Ok(st) if st.success() => {
                    println!("[open] Opened Web UI in default browser.");
                    let _ = std::io::stdout().flush();
                }
                _ => eprintln!("[open] Could not open browser automatically; open the Local URL above."),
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
                println!("[quit] Shutdown requested from Web UI.");
            }
            _ = tokio::signal::ctrl_c() => {
                println!("\n[quit] Shutdown requested via Ctrl+C.");
            }
        }
        println!("[quit] photocull stopped.");
        let _ = std::io::stdout().flush();
    })
    .await
    {
        eprintln!("[error] Server error: {}", e);
        std::process::exit(1);
    }
    // Exit promptly even if background worker threads are mid-call.
    std::process::exit(0);
}
