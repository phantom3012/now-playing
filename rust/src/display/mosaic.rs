//! Drifting album-art mosaic screensaver state manager.
//!
//! Scans `album_cache/*.png`, deduplicates files by content hash so identical
//! cover art never repeats in the pool, keeps up to [`MAX_ACTIVE_TILES`]
//! strictly distinct tiles visible at once, and drifts them smoothly across
//! the `CLOCK` screensaver canvas.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::fs;
use std::hash::{Hash, Hasher};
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

/// Manages the rotating bag of unique cached album covers and active tiles.
pub struct MosaicState {
    paths: Vec<PathBuf>,
    seen_hashes: HashSet<u64>,
    seen_phashes: Vec<u64>,
    tiles: Vec<MosaicTile>,
    next_cursor: usize,
    seed: u64,
}

fn hash_cover_file(path: &Path) -> Option<(u64, Option<u64>)> {
    let bytes = fs::read(path).ok()?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    let exact = hasher.finish();
    let visual = crate::display::assets::perceptual_hash_8x8(&bytes);
    Some((exact, visual))
}

impl MosaicState {
    /// Scans `cache_dir` for unique `.png` covers and seeds distinct active tiles.
    pub fn from_cache_dir(cache_dir: &Path) -> Self {
        let mut raw_paths = Vec::new();
        if let Ok(entries) = fs::read_dir(cache_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("png"))
                {
                    raw_paths.push(p);
                }
            }
        }
        raw_paths.sort();

        let mut state = Self {
            paths: Vec::with_capacity(raw_paths.len()),
            seen_hashes: HashSet::new(),
            seen_phashes: Vec::new(),
            tiles: Vec::with_capacity(MAX_ACTIVE_TILES),
            next_cursor: 0,
            seed: 0x9E37_79B9_7F4A_7C15,
        };
        for p in raw_paths {
            state.add_if_unique(p);
        }

        let count = state.paths.len().min(MAX_ACTIVE_TILES);
        for i in 0..count {
            let mut tile = state.spawn_tile(i, None);
            // Stagger initial lifespans so tiles fade asynchronously.
            tile.age = f32::from(u8::try_from(i).unwrap_or(0)) * 2.1;
            state.tiles.push(tile);
        }
        state
    }

    /// Adds `path` to the rotating mosaic pool if neither its exact byte hash
    /// nor its 8x8 perceptual `aHash` (`Hamming <= 4`) matches an existing cover.
    pub fn add_if_unique(&mut self, path: PathBuf) -> bool {
        if self.paths.iter().any(|existing| existing == &path) {
            return false;
        }
        let Some((exact, visual)) = hash_cover_file(&path) else {
            return false;
        };
        if !self.seen_hashes.insert(exact) {
            return false;
        }
        if let Some(vh) = visual {
            if self
                .seen_phashes
                .iter()
                .any(|&existing| (existing ^ vh).count_ones() <= 4)
            {
                return false;
            }
            self.seen_phashes.push(vh);
        }
        self.paths.push(path);
        true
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
                // Keep mosaic tiles clear of the top-right Wi-Fi indicator.
                if t.x > 0.82 && t.y < 0.18 {
                    t.vx = -t.vx.abs();
                    t.vy = t.vy.abs();
                }

                let fade_in = (t.age / fade_dur).clamp(0.0, 1.0);
                let fade_out = ((t.lifetime - t.age) / fade_dur).clamp(0.0, 1.0);
                t.alpha = fade_in.min(fade_out);
                t.age >= t.lifetime
            };
            if expired {
                let old_idx = self.tiles[i].path_idx;
                self.tiles[i] = self.spawn_tile(i, Some(old_idx));
            }
        }
    }

    /// Picks the next `path_idx` that is not currently displayed in any other slot.
    fn next_unique_path_idx(&mut self, exclude_old: Option<usize>) -> usize {
        let len = self.paths.len();
        if len == 0 {
            return 0;
        }
        for _ in 0..len {
            let candidate = self.next_cursor % len;
            self.next_cursor = self.next_cursor.wrapping_add(1);
            let in_use = self.tiles.iter().any(|t| t.path_idx == candidate);
            let is_old = exclude_old == Some(candidate) && len > self.tiles.len();
            if !in_use && !is_old {
                return candidate;
            }
        }
        let fallback = self.next_cursor % len;
        self.next_cursor = self.next_cursor.wrapping_add(1);
        fallback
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

    fn spawn_tile(&mut self, slot: usize, exclude_old: Option<usize>) -> MosaicTile {
        let path_idx = self.next_unique_path_idx(exclude_old);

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
