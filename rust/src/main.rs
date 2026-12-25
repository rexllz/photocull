mod bridge;
mod db;
mod grouping;
mod model;
mod scanner;
mod server;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Command;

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
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), cli.port);
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(_) => {
            eprintln!("Port {} is in use; pass --port with another number.", cli.port);
            std::process::exit(1);
        }
    };
    let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(cli.port);
    let app = AppState::new(actual_port);

    if let Some(folder) = &cli.folder {
        if let Some(err) = app.open_folder(folder, false) {
            eprintln!("{} ({})", err, folder);
            std::process::exit(1);
        }
    }

    let url = format!("http://127.0.0.1:{}/?k={}", actual_port, app.token());
    println!("photocull (Rust) is running. Open this link (Ctrl+C to quit):\n  {}", url);
    if !cli.no_open {
        let _ = Command::new("open").arg(&url).spawn();
    }

    let shutdown_app = std::sync::Arc::clone(&app);
    let router = build_router(app);
    if let Err(e) = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        tokio::select! {
            _ = shutdown_app.shutdown_notify.notified() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        println!("\nphotocull stopped.");
    })
    .await
    {
        eprintln!("Server error: {}", e);
        std::process::exit(1);
    }
    // Exit promptly even if background worker threads are mid-call.
    std::process::exit(0);
}
