#![forbid(unsafe_code)]

use std::net::SocketAddr;

use clap::{Parser, Subcommand};
use pd_fx::config::AppConfig;
use pd_fx::db::Database;
use pd_fx::mcp::run_mcp_stdio;
use pd_fx::queue::JobCoordinator;
use pd_fx::sfx::search_sfx_library;
use pd_fx::web::build_router;
use tokio::process::Command;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "pd-fx", version, about = "Fast, secure Rust AI reel-editing engine with WhatsApp QR + Cloud API and Antigravity MCP")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the HTTP/PWA intake server, FFmpeg worker pool, and WhatsApp endpoints (default)
    Serve,
    /// Run the native Rust MCP server over stdio for Antigravity
    Mcp,
    /// Check FFmpeg, SQLite, SFX library, and security defaults
    Health,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let config = AppConfig::from_env();
    let db = Database::open(&config.db_path)?;

    match cli.command.unwrap_or(Commands::Serve) {
        Commands::Mcp => run_mcp_stdio(config, db).await,
        Commands::Health => {
            let ffmpeg_ok = Command::new("ffmpeg").arg("-version").output().await.map(|o| o.status.success()).unwrap_or(false);
            let ffprobe_ok = Command::new("ffprobe").arg("-version").output().await.map(|o| o.status.success()).unwrap_or(false);
            let sfx = search_sfx_library(&config.sfx_dir, None, None, None, 100);
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": ffmpeg_ok && ffprobe_ok,
                    "ffmpeg": ffmpeg_ok,
                    "ffprobe": ffprobe_ok,
                    "db_path": config.db_path,
                    "workspaces_dir": config.workspaces_dir,
                    "sfx_tracks_indexed": sfx.total_in_library,
                    "wa_qr_enabled": config.wa_qr_enabled,
                    "wa_cloud_enabled": config.wa_cloud_enabled,
                }))?
            );
            Ok(())
        }
        Commands::Serve => {
            tracing_subscriber::fmt()
                .with_env_filter(EnvFilter::from_default_env().add_directive("pd_fx=info".parse()?))
                .init();

            let coordinator = JobCoordinator::new(config.clone(), db.clone());
            // Recover any jobs interrupted in normalizing/queued across restarts
            if let Ok(stuck) = db.list_jobs(None, Some(&["normalizing", "queued"]), 25) {
                for j in stuck {
                    tracing::info!("Resuming interrupted job {}", j.job_id);
                    coordinator.spawn_process_job(j.job_id);
                }
            }
            let app = build_router(config.clone(), coordinator);
            let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;
            let url = format!("http://localhost:{}", config.port);
            tracing::info!("pd-fx server listening on http://{addr}");
            tracing::info!("Mobile 4K PWA -> {}", config.public_base_url);

            // Auto-open browser on desktop (Windows/macOS/Linux)
            let open_url = url.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                let _ = open_browser(&open_url);
            });

            let listener = tokio::net::TcpListener::bind(addr).await?;
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await?;
            Ok(())
        }
    }
}

fn open_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd").args(["/C", "start", url]).spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()?;
    }
    Ok(())
}
