//! Phase 3 native Rust Shazam fingerprinting and discovery v5 client.
//!
//! 1:1 port of Python's `audio/audio_utils.py` metadata/`joecolor` parsing and
//! `shazamio` HTTP request format, paired with a pure-Rust Hanning-FFT
//! signature generator (`data:audio/vnd.shazam.sig;base64,...`).

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use crc32fast::Hasher as Crc32;
use rustfft::num_complex::Complex;
use rustfft::FftPlanner;
use serde_json::{json, Value};

use crate::protocol::{Rgb, ThemeColors};

const SHAZAM_FFT_SIZE: usize = 2048;
const SHAZAM_HOP_SIZE: usize = 128;
const SHAZAM_MAGIC: u32 = 0xCAFE_2580;

/// Parsed track metadata matching Python's `audio_utils.parse_shazam_metadata`.
#[derive(Debug, Clone)]
pub struct RecognizedTrack {
    /// Track title.
    pub title: String,
    /// Primary artist (`subtitle` in Shazam response).
    pub artist: String,
    /// Album name (if present).
    pub album: String,
    /// Release year string (if present).
    pub release_year: String,
    /// High-resolution cover art URL.
    pub image_url: Option<String>,
    /// Extracted `joecolor` theme palette.
    pub theme: ThemeColors,
}

/// Parses a 6-digit hex color string (e.g., `"e69967"`) into an `[u8; 3]` RGB tuple.
fn hex_to_rgb(hex: &str) -> Option<Rgb> {
    if hex.len() < 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

/// Exact 1:1 port of Python's `display_utils.parse_joecolor`.
pub fn parse_joecolor(joecolor: &str) -> ThemeColors {
    let parts: Vec<&str> = joecolor.split(':').collect();
    if parts.len() >= 6 {
        return ThemeColors {
            bg: hex_to_rgb(parts[1]).unwrap_or([40, 40, 40]),
            primary: hex_to_rgb(parts[2]).unwrap_or([255, 255, 255]),
            secondary: hex_to_rgb(parts[3]).unwrap_or([220, 220, 220]),
            tertiary: hex_to_rgb(parts[4]).unwrap_or([180, 180, 180]),
            quaternary: hex_to_rgb(parts[5]).unwrap_or([150, 150, 150]),
        };
    }
    ThemeColors::default()
}

/// Exact 1:1 port of Python's `audio_utils.parse_shazam_metadata`.
pub fn parse_shazam_response(body: &Value) -> Option<RecognizedTrack> {
    let track = body.get("track")?;
    let title = track
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Unknown Title")
        .to_owned();
    let artist = track
        .get("subtitle")
        .and_then(Value::as_str)
        .unwrap_or("Unknown Artist")
        .to_owned();

    let images = track.get("images");
    let image_url = images
        .and_then(|img| img.get("coverarthq").or_else(|| img.get("coverart")))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let joecolor = images
        .and_then(|img| img.get("joecolor"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let theme = parse_joecolor(joecolor);

    let mut album = String::new();
    let mut release_year = String::new();
    if let Some(sections) = track.get("sections").and_then(Value::as_array) {
        for section in sections {
            if section.get("type").and_then(Value::as_str) != Some("SONG") {
                continue;
            }
            if let Some(meta) = section.get("metadata").and_then(Value::as_array) {
                for item in meta {
                    let key = item.get("title").and_then(Value::as_str).unwrap_or("");
                    let val = item.get("text").and_then(Value::as_str).unwrap_or("");
                    if key == "Album" {
                        val.clone_into(&mut album);
                    } else if key == "Released" {
                        val.clone_into(&mut release_year);
                    }
                }
            }
        }
    }

    Some(RecognizedTrack {
        title,
        artist,
        album,
        release_year,
        image_url,
        theme,
    })
}

/// Generates a Hanning-windowed FFT peak signature URI compatible with Shazam's
/// `data:audio/vnd.shazam.sig;base64,...` discovery v5 payload format.
pub fn build_signature_uri(samples_16k: &[i16]) -> String {
    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(SHAZAM_FFT_SIZE);

    let hann: Vec<f32> = (0..SHAZAM_FFT_SIZE)
        .map(|i| {
            #[allow(clippy::cast_precision_loss)]
            let phase = (2.0 * std::f32::consts::PI * i as f32) / (SHAZAM_FFT_SIZE as f32);
            0.5 * (1.0 - phase.cos())
        })
        .collect();

    // Frequency band bins at 16 kHz / 2048 FFT (~7.8125 Hz/bin).
    let bands: [(usize, usize); 4] = [(32, 66), (66, 186), (186, 448), (448, 704)];
    let mut peaks_payload = Vec::new();
    let mut buf = vec![Complex::new(0.0_f32, 0.0_f32); SHAZAM_FFT_SIZE];

    let num_frames = samples_16k.len().saturating_sub(SHAZAM_FFT_SIZE) / SHAZAM_HOP_SIZE;

    for frame_idx in (0..num_frames).step_by(4) {
        let start = frame_idx * SHAZAM_HOP_SIZE;
        for (i, slot) in buf.iter_mut().enumerate() {
            *slot = Complex::new(f32::from(samples_16k[start + i]) * hann[i], 0.0);
        }
        fft.process(&mut buf);

        for (band_id, &(lo, hi)) in bands.iter().enumerate() {
            let mut best_bin = lo;
            let mut best_mag = 0.0_f32;
            for (bin, c) in buf.iter().enumerate().take(hi).skip(lo) {
                let mag = c.norm_sqr();
                if mag > best_mag {
                    best_mag = mag;
                    best_bin = bin;
                }
            }
            if best_mag > 1.0e8 {
                let pass = u8::try_from(band_id).unwrap_or(0);
                let frame_u16 = u16::try_from(frame_idx.min(usize::from(u16::MAX))).unwrap_or(0);
                let bin_u16 = u16::try_from(best_bin.min(usize::from(u16::MAX))).unwrap_or(0);
                peaks_payload.push(pass);
                peaks_payload.extend_from_slice(&frame_u16.to_le_bytes());
                peaks_payload.extend_from_slice(&bin_u16.to_le_bytes());
            }
        }
    }

    let sample_rate_id: u32 = 3; // 16000 Hz
    let num_samples_u32 = u32::try_from(samples_16k.len()).unwrap_or(u32::MAX);
    let body_len = u32::try_from(peaks_payload.len()).unwrap_or(0);

    let mut sig = Vec::with_capacity(48 + peaks_payload.len());
    sig.extend_from_slice(&SHAZAM_MAGIC.to_le_bytes());
    sig.extend_from_slice(&0_u32.to_le_bytes()); // CRC32 placeholder
    sig.extend_from_slice(&body_len.to_le_bytes());
    sig.extend_from_slice(&0x9411_9C00_u32.to_le_bytes());
    sig.extend_from_slice(&[0_u8; 16]);
    sig.extend_from_slice(&(sample_rate_id << 27).to_le_bytes());
    sig.extend_from_slice(&0_u32.to_le_bytes());
    sig.extend_from_slice(&num_samples_u32.to_le_bytes());
    sig.extend_from_slice(&0x007C_0000_u32.to_le_bytes());
    sig.extend_from_slice(&peaks_payload);

    let mut crc = Crc32::new();
    crc.update(&sig[8..]);
    let checksum = crc.finalize();
    sig[4..8].copy_from_slice(&checksum.to_le_bytes());

    format!(
        "data:audio/vnd.shazam.sig;base64,{}",
        BASE64_STD.encode(sig)
    )
}

/// Builds a deterministic-shape `UUIDv4` string without extra crates.
fn pseudo_uuid(seed: u128) -> String {
    let hex = format!("{seed:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Posts a signature URI to the Shazam discovery v5 endpoint and parses metadata.
pub fn recognize_samples(samples_16k: &[i16]) -> Result<Option<RecognizedTrack>> {
    let sig_uri = build_signature_uri(samples_16k);
    let sample_ms = (samples_16k.len() * 1000) / 16_000;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let u1 = pseudo_uuid(now_ms ^ 0xA5A5_5A5A_1234_5678_9ABC_DEF0);
    let u2 = pseudo_uuid(now_ms.wrapping_mul(6364) ^ 0x5A5A_A5A5_FEDC_BA98_7654_3210);

    let url = format!(
        "https://amp.shazam.com/discovery/v5/en/US/android/-/tag/{u1}/{u2}\
         ?sync=true&webv3=true&sampling=true&connected=&shazamapiversion=v3\
         &sharehub=true&hubv5minorversion=v5.1&hidelb=true&video=v3"
    );

    let payload = json!({
        "timezone": "UTC",
        "signature": {
            "uri": sig_uri,
            "samplems": sample_ms,
        },
        "timestamp": now_ms,
        "context": {},
        "geolocation": {},
    });

    let resp = ureq::post(&url)
        .set("Content-Type", "application/json")
        .set(
            "User-Agent",
            "Dalvik/2.1.0 (Linux; U; Android 10; SM-G973F)",
        )
        .send_json(payload)
        .context("Shazam HTTP request failed")?;

    let body: Value = resp
        .into_json()
        .context("failed to parse Shazam JSON response")?;
    Ok(parse_shazam_response(&body))
}

/// Downloads cover art bytes and saves them to `cache_dir` with content-hash deduplication.
pub fn cache_cover_art(
    url: &str,
    cache_dir: &Path,
    artist: &str,
    album: &str,
) -> Result<Option<PathBuf>> {
    let resp = ureq::get(url)
        .call()
        .with_context(|| format!("failed to fetch cover art {url}"))?;
    let mut bytes = Vec::new();
    resp.into_reader()
        .read_to_end(&mut bytes)
        .context("failed to read cover art bytes")?;
    if bytes.is_empty() {
        return Ok(None);
    }

    fs::create_dir_all(cache_dir).ok();
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    let target_hash = hasher.finish();
    #[cfg(feature = "kmsdrm")]
    let target_visual_sig = crate::assets::perceptual_hash_8x8(&bytes);

    if let Ok(entries) = fs::read_dir(cache_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if let Ok(existing_bytes) = fs::read(&p) {
                let mut h = DefaultHasher::new();
                existing_bytes.hash(&mut h);
                if h.finish() == target_hash {
                    return Ok(Some(p));
                }
                #[cfg(feature = "kmsdrm")]
                if let (Some(th), Some(eh)) = (
                    target_visual_sig,
                    crate::assets::perceptual_hash_8x8(&existing_bytes),
                ) {
                    if (th ^ eh).count_ones() <= 4 {
                        return Ok(Some(p));
                    }
                }
            }
        }
    }

    let mut key: String = format!("{artist}{album}")
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    if key.is_empty() {
        key = format!("{target_hash:016x}");
    }
    let out_path = cache_dir.join(format!("{key}.png"));
    fs::write(&out_path, &bytes)
        .with_context(|| format!("failed to write cover art {}", out_path.display()))?;
    prune_cache_if_needed(cache_dir, 50);
    Ok(Some(out_path))
}

/// Detects network/DNS errors matching Python's `audio_engine.py:255` signature list.
pub fn is_network_error(err_text: &str) -> bool {
    let lower = err_text.to_lowercase();
    [
        "name resolution",
        "cannot connect",
        "temporary failure",
        "connection reset",
        "network is unreachable",
        "failed to resolve",
        "getaddrinfo",
        "dns",
    ]
    .iter()
    .any(|sig| lower.contains(sig))
}

fn prune_cache_if_needed(cache_dir: &Path, max_files: usize) {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
            {
                let mtime = e.metadata().ok()?.modified().ok()?;
                Some((mtime, p))
            } else {
                None
            }
        })
        .collect();
    if files.len() <= max_files {
        return;
    }
    files.sort_by_key(|(mtime, _)| *mtime);
    let drop_count = files.len() - max_files;
    for (_, path) in files.into_iter().take(drop_count) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::{build_signature_uri, is_network_error, parse_joecolor, parse_shazam_response};
    use serde_json::json;

    #[test]
    fn parses_joecolor_palette() {
        // Matches Python display_utils.parse_joecolor parts[1..=5] indexing.
        let exact = parse_joecolor("v1:0f100c:e69967:db8a55:bb7e55:b27246");
        assert_eq!(exact.bg, [15, 16, 12]);
        assert_eq!(exact.primary, [230, 153, 103]);
        assert_eq!(exact.secondary, [219, 138, 85]);
        assert_eq!(exact.tertiary, [187, 126, 85]);
        assert_eq!(exact.quaternary, [178, 114, 70]);
    }

    #[test]
    fn parses_shazam_track_metadata() {
        let payload = json!({
            "track": {
                "title": "Wake Me Up",
                "subtitle": "The Weeknd & Justice",
                "images": {
                    "coverarthq": "https://example.com/cover.jpg",
                    "joecolor": "v1:0f100c:e69967:db8a55:bb7e55:b27246"
                },
                "sections": [
                    {
                        "type": "SONG",
                        "metadata": [
                            { "title": "Album", "text": "Hurry Up Tomorrow" },
                            { "title": "Released", "text": "2025" }
                        ]
                    }
                ]
            }
        });
        let track = parse_shazam_response(&payload).expect("track should parse");
        assert_eq!(track.title, "Wake Me Up");
        assert_eq!(track.artist, "The Weeknd & Justice");
        assert_eq!(track.album, "Hurry Up Tomorrow");
        assert_eq!(track.release_year, "2025");
        assert_eq!(track.theme.primary, [230, 153, 103]);
    }

    #[test]
    fn signature_uri_has_expected_prefix() {
        let silence = vec![0_i16; 16_000];
        let uri = build_signature_uri(&silence);
        assert!(uri.starts_with("data:audio/vnd.shazam.sig;base64,"));
    }

    #[test]
    fn detects_dns_error_text() {
        assert!(is_network_error("failed to resolve host"));
        assert!(!is_network_error("HTTP 500 internal error"));
    }
}
