//! Now Playing — Rust display daemon & standalone native runtime entrypoint.

mod app;
mod audio;
mod common;
mod display;

use crate::common::ipc;
#[cfg(feature = "kmsdrm")]
use crate::display::renderer;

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

use crate::common::config::{Config, DisplayMode};
use crate::common::protocol::DisplayMessage;
use crate::common::wifi::WifiStatus;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let Some((standalone, display_mode, brightness, mic_gain, yamnet_threshold)) = parse_cli_args()
    else {
        return Ok(());
    };
    let repo_root = std::env::current_dir()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let mut config = Config::from_repo_root(repo_root.clone());
    config.display_mode = display_mode;
    config.brightness = brightness;
    config.mic_gain = mic_gain;
    config.yamnet_threshold = yamnet_threshold;
    info!(
        mode = if standalone { "standalone" } else { "ipc" },
        display = ?config.display_mode,
        brightness = format!("{:.0}%", config.brightness * 100.0),
        mic_gain = format!("{:.2}", config.mic_gain),
        yamnet_threshold = format!("{:.2}", config.yamnet_threshold),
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
        Some(app::spawn_standalone_backend(
            repo_root,
            config.mic_gain,
            config.yamnet_threshold,
            tx,
            &shutdown,
        ))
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

fn print_help() {
    println!(
        "now-playing-rs -- Native Rust GLES2 ambient music display\n\
\nUSAGE:\n\
    now-playing-rs [OPTIONS]\n\
\nOPTIONS:\n\
    --standalone                Run full native Rust audio/ML/Shazam (no Python)\n\
    --display <standard|vinyl>  Artwork layout mode (default: standard)\n\
    --brightness <0.1..=1.0>    Software brightness multiplier (default: 0.50; env: NOWPLAYING_BRIGHTNESS)\n\
    --mic-gain <0.1..=6.0>      Software mic gain boost (default: 1.80; env: NOWPLAYING_MIC_GAIN)\n\
    --yamnet-threshold <0.05..=0.95>\n\
                                YAMNet music confidence gate (default: 0.30; env: NOWPLAYING_YAMNET_THRESHOLD)\n\
    -h, --help                  Print this help and exit"
    );
}

fn parse_cli_args() -> Option<(bool, DisplayMode, f32, f32, f32)> {
    let mut standalone = false;
    let mut display_mode = DisplayMode::Standard;
    let mut brightness = std::env::var("NOWPLAYING_BRIGHTNESS")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(0.50)
        .clamp(0.1, 1.0);
    let mut mic_gain = std::env::var("NOWPLAYING_MIC_GAIN")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(1.80)
        .clamp(0.1, 6.0);
    let mut yamnet_threshold = std::env::var("NOWPLAYING_YAMNET_THRESHOLD")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(0.30)
        .clamp(0.05, 0.95);

    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        if arg == "-h" || arg == "--help" {
            print_help();
            return None;
        } else if arg == "--standalone" {
            standalone = true;
        } else if arg == "--display" {
            if let Some(val) = iter.next() {
                display_mode = if val.eq_ignore_ascii_case("vinyl") {
                    DisplayMode::Vinyl
                } else {
                    DisplayMode::Standard
                };
            }
        } else if let Some(val) = arg.strip_prefix("--display=") {
            display_mode = if val.eq_ignore_ascii_case("vinyl") {
                DisplayMode::Vinyl
            } else {
                DisplayMode::Standard
            };
        } else if arg == "--brightness" {
            if let Some(val) = iter.next().and_then(|v| v.parse::<f32>().ok()) {
                brightness = val.clamp(0.1, 1.0);
            }
        } else if let Some(val) = arg
            .strip_prefix("--brightness=")
            .and_then(|v| v.parse::<f32>().ok())
        {
            brightness = val.clamp(0.1, 1.0);
        } else if arg == "--mic-gain" {
            if let Some(val) = iter.next().and_then(|v| v.parse::<f32>().ok()) {
                mic_gain = val.clamp(0.1, 6.0);
            }
        } else if let Some(val) = arg
            .strip_prefix("--mic-gain=")
            .and_then(|v| v.parse::<f32>().ok())
        {
            mic_gain = val.clamp(0.1, 6.0);
        } else if arg == "--yamnet-threshold" {
            if let Some(val) = iter.next().and_then(|v| v.parse::<f32>().ok()) {
                yamnet_threshold = val.clamp(0.05, 0.95);
            }
        } else if let Some(val) = arg
            .strip_prefix("--yamnet-threshold=")
            .and_then(|v| v.parse::<f32>().ok())
        {
            yamnet_threshold = val.clamp(0.05, 0.95);
        }
    }
    Some((
        standalone,
        display_mode,
        brightness,
        mic_gain,
        yamnet_threshold,
    ))
}
