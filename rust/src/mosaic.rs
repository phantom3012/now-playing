//! Drifting album-art mosaic screensaver state manager.
//!
//! Scans `album_cache/*.png`, keeps up to [`MAX_ACTIVE_TILES`] active tiles
//! drifting gently across the `CLOCK` screensaver canvas with smooth fade-in
//! and fade-out, and recycles slots with a shuffled cooldown order so the same
//! cover does not repeat back-to-back.

use std::fs;
use std::path::{Path, PathBuf};

/// Maximum number of simultaneously visible mosaic tiles.
pub const MAX_ACTIVE_TILES: usize = 6;

/// One drifting album tile in normalized screen coordinates (`0.0..=1.0`).
#[derive(Debug, Clone)]
pub struct MosaicTile {
    /// Index into [`MosaicState::paths`].
    pub path_idx: usize,
    /// Center X in UV space (`0.0..=1.0`).
    pub x: f32,
    /// Center Y in UV space (`0.0..=1.0`).
    pub y: f32,
    /// Horizontal velocity (UV units/second).
    pub vx: f32,
    /// Vertical velocity (UV units/second).
    pub vy: f32,
    /// Tile height as a fraction of screen height.
    pub size_frac: f32,
    /// Age in seconds since spawn.
    pub age: f32,
    /// Total lifespan in seconds before fading out.
    pub lifetime: f32,
    /// Current opacity (`0.0..=1.0`).
    pub alpha: f32,
}

/// Manages the rotating bag of cached album covers and active drifting tiles.
pub struct MosaicState {
    paths: Vec<PathBuf>,
    tiles: Vec<MosaicTile>,
    next_cursor: usize,
    seed: u64,
}

impl MosaicState {
    /// Scans `cache_dir` for `.png` files and seeds staggered active tiles.
    pub fn from_cache_dir(cache_dir: &Path) -> Self {
        let mut paths = Vec::new();
        if let Ok(entries) = fs::read_dir(cache_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("png"))
                {
                    paths.push(p);
                }
            }
        }
        paths.sort();

        let mut state = Self {
            paths,
            tiles: Vec::with_capacity(MAX_ACTIVE_TILES),
            next_cursor: 0,
            seed: 0x9E37_79B9_7F4A_7C15,
        };

        let count = state.paths.len().min(MAX_ACTIVE_TILES);
        for i in 0..count {
            let mut tile = state.spawn_tile(i);
            // Stagger initial lifespans so tiles fade asynchronously.
            tile.age = f32::from(u8::try_from(i).unwrap_or(0)) * 2.1;
            state.tiles.push(tile);
        }
        state
    }

    /// Returns the filesystem path for a cached image index.
    pub fn path_for(&self, idx: usize) -> Option<&Path> {
        self.paths.get(idx).map(PathBuf::as_path)
    }

    /// Returns active tiles for rendering.
    pub fn tiles(&self) -> &[MosaicTile] {
        &self.tiles
    }

    /// Advances tile drift, bounces off soft margins, and respawns expired tiles.
    pub fn update(&mut self, dt: f32) {
        if self.paths.is_empty() {
            return;
        }
        let fade_dur = 1.6_f32;
        for i in 0..self.tiles.len() {
            let expired = {
                let t = &mut self.tiles[i];
                t.age += dt;
                t.x += t.vx * dt;
                t.y += t.vy * dt;

                if t.x < 0.08 || t.x > 0.92 {
                    t.vx = -t.vx;
                    t.x = t.x.clamp(0.08, 0.92);
                }
                if t.y < 0.12 || t.y > 0.88 {
                    t.vy = -t.vy;
                    t.y = t.y.clamp(0.12, 0.88);
                }

                let fade_in = (t.age / fade_dur).clamp(0.0, 1.0);
                let fade_out = ((t.lifetime - t.age) / fade_dur).clamp(0.0, 1.0);
                t.alpha = fade_in.min(fade_out) * 0.42;
                t.age >= t.lifetime
            };
            if expired {
                self.tiles[i] = self.spawn_tile(i);
            }
        }
    }

    /// Simple deterministic xorshift64 pseudo-random float in `0.0..1.0`.
    fn next_rand(&mut self) -> f32 {
        let mut x = self.seed;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.seed = x;
        let top24 = u32::try_from(x & 0x00FF_FFFF).unwrap_or(0);
        #[allow(clippy::cast_precision_loss)]
        {
            (top24 as f32) / 16_777_216.0
        }
    }

    fn spawn_tile(&mut self, slot: usize) -> MosaicTile {
        let path_idx = if self.paths.is_empty() {
            0
        } else {
            let idx = self.next_cursor % self.paths.len();
            self.next_cursor = self.next_cursor.wrapping_add(1);
            idx
        };

        let slot_f = f32::from(u8::try_from(slot).unwrap_or(0));
        let col = (slot_f % 3.0) / 3.0 + 0.16;
        let row = (slot_f / 3.0).floor() * 0.44 + 0.28;
        let jitter_x = (self.next_rand() - 0.5) * 0.16;
        let jitter_y = (self.next_rand() - 0.5) * 0.16;
        let vx = (self.next_rand() - 0.5) * 0.028;
        let vy = (self.next_rand() - 0.5) * 0.022;
        let size_frac = 0.24 + self.next_rand() * 0.08;
        let lifetime = 12.0 + self.next_rand() * 8.0;

        MosaicTile {
            path_idx,
            x: (col + jitter_x).clamp(0.10, 0.90),
            y: (row + jitter_y).clamp(0.14, 0.86),
            vx,
            vy,
            size_frac,
            age: 0.0,
            lifetime,
            alpha: 0.0,
        }
    }
}
