//! Phase 1 NDJSON protocol types sent over `/tmp/nowplaying.sock`.

use serde::{Deserialize, Serialize};

/// RGB color tuple (`0..=255`).
pub type Rgb = [u8; 3];

/// Theme palette extracted from Shazam `joecolor`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ThemeColors {
    pub bg: Rgb,
    pub primary: Rgb,
    pub secondary: Rgb,
    pub tertiary: Rgb,
    pub quaternary: Rgb,
}

impl Default for ThemeColors {
    fn default() -> Self {
        Self {
            bg: [20, 20, 24],
            primary: [100, 140, 210],
            secondary: [160, 110, 190],
            tertiary: [40, 50, 75],
            quaternary: [220, 224, 232],
        }
    }
}

/// A message sent from the Python audio/Shazam backend to the Rust display.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DisplayMessage {
    /// Updates the idle/startup status message.
    Status {
        message: String,
        #[serde(default = "default_true")]
        fade: bool,
    },
    /// Transitions to the mosaic clock screensaver.
    Clock,
    /// Displays a newly recognized track.
    Track {
        title: String,
        artist: String,
        #[serde(default)]
        album: String,
        #[serde(default)]
        release_year: String,
        #[serde(default)]
        cover_art_path: Option<String>,
        #[serde(default)]
        theme: ThemeColors,
    },
    /// Updates the smoothed microphone RMS level (`0.0..=1.0`).
    Rms { level: f32 },
    /// Toggles the top-right scanning spinner while a track is displayed.
    Refreshing {
        active: bool,
        #[serde(default)]
        retry_text: String,
    },
}

fn default_true() -> bool {
    true
}

/// Parses a single NDJSON line into a [`DisplayMessage`].
pub fn parse_line(line: &str) -> serde_json::Result<DisplayMessage> {
    serde_json::from_str(line.trim())
}
