//! Shared path and runtime configuration for the Rust display daemon.

use std::path::{Path, PathBuf};

/// Default Unix domain socket path for Phase 1 Python -> Rust IPC.
pub const DEFAULT_SOCKET_PATH: &str = "/tmp/nowplaying.sock";

/// Visual layout mode matching Python `main.py --display`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DisplayMode {
    /// Album sleeve with drop shadow and audio-reactive glow (default, matches Python).
    #[default]
    Standard,
    /// Album sleeve with a spinning vinyl record emerging from behind it.
    Vinyl,
}

/// Runtime configuration derived from the repository layout.
#[derive(Debug, Clone)]
pub struct Config {
    /// Path to the Unix domain socket listened on by the display.
    pub socket_path: PathBuf,
    /// Shared album art cache directory (`<repo>/album_cache`).
    pub album_cache_dir: PathBuf,
    /// Shared fonts/resources directory (`<repo>/resources`).
    pub resources_dir: PathBuf,
    /// Target frame rate for the display loop.
    pub target_fps: u32,
    /// Selected display layout (`standard` or `vinyl`).
    pub display_mode: DisplayMode,
    /// Software brightness multiplier (`0.1..=1.0`).
    pub brightness: f32,
    /// Software microphone gain multiplier (`0.1..=6.0`).
    pub mic_gain: f32,
    /// `YAMNet` music confidence threshold (`0.05..=0.95`).
    pub yamnet_threshold: f32,
}

impl Config {
    /// Builds a [`Config`] rooted at `repo_root`.
    pub fn from_repo_root(repo_root: impl AsRef<Path>) -> Self {
        let root = repo_root.as_ref();
        Self {
            socket_path: PathBuf::from(DEFAULT_SOCKET_PATH),
            album_cache_dir: root.join("album_cache"),
            resources_dir: root.join("resources"),
            target_fps: 60,
            display_mode: DisplayMode::Standard,
            brightness: 0.50,
            mic_gain: 1.8,
            yamnet_threshold: 0.30,
        }
    }
}
