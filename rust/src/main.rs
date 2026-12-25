//! Now Playing — Rust display daemon & standalone native runtime entrypoint.

mod app;
#[cfg(feature = "kmsdrm")]
mod assets;
mod audio;
mod config;
mod ipc;
mod ml;
#[cfg(feature = "kmsdrm")]
mod mosaic;
mod protocol;
#[cfg(feature = "kmsdrm")]
mod renderer;
mod shazam;
#[cfg(feature = "kmsdrm")]
mod text;
mod wifi;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
#[cfg(not(feature = "kmsdrm"))]
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::Arc;
#[cfg(not(feature = "kmsdrm"))]
use std::time::Duration;

use anyhow::Result;
#[cfg(not(feature = "kmsdrm"))]
use signal_hook::consts::SIGTERM;
#[cfg(not(feature = "kmsdrm"))]
use signal_hook::flag;
use tracing::info;

use crate::config::Config;
use crate::protocol::DisplayMessage;
use crate::wifi::WifiStatus;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let standalone = std::env::args().any(|arg| arg == "--standalone");
    let repo_root = std::env::current_dir()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let config = Config::from_repo_root(repo_root.clone());
    info!(
        mode = if standalone { "standalone" } else { "ipc" },
        socket = %config.socket_path.display(),
        cache = %config.album_cache_dir.display(),
        resources = %config.resources_dir.display(),
        target_fps = config.target_fps,
        "Starting now-playing-rs"
    );

    let shutdown = Arc::new(AtomicBool::new(false));
    #[cfg(not(feature = "kmsdrm"))]
    flag::register(SIGTERM, Arc::clone(&shutdown))?;

    let (tx, rx) = mpsc::channel::<DisplayMessage>();
    let _audio_guard = if standalone {
        Some(app::spawn_standalone_backend(repo_root, tx, &shutdown))
    } else {
        ipc::spawn_ipc_server(&config.socket_path, tx)?;
        None
    };

    let wifi = WifiStatus::read();
    info!(
        connected = wifi.connected,
        bars = wifi.bars,
        "Initial Wi-Fi status"
    );

    #[cfg(feature = "kmsdrm")]
    {
        renderer::run_gles2_loop(&config, &rx, &shutdown)?;
    }

    #[cfg(not(feature = "kmsdrm"))]
    {
        while !shutdown.load(Ordering::Relaxed) {
            while let Ok(msg) = rx.try_recv() {
                info!(?msg, "Received message");
            }
            std::thread::sleep(Duration::from_millis(16));
        }
    }

    info!("SIGTERM received; shutting down cleanly");
    Ok(())
}
