//! Shared path and runtime configuration for the Rust display daemon.

use std::path::{Path, PathBuf};

/// Default Unix domain socket path for Phase 1 Python → Rust IPC.
pub const DEFAULT_SOCKET_PATH: &str = "/tmp/nowplaying.sock";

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
        }
    }
}
