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

use crate::common::protocol::{Rgb, ThemeColors};

const SHAZAM_FFT_SIZE: usize = 2048;
const SHAZAM_FFT_BINS: usize = 1025;
const SHAZAM_HOP_SIZE: usize = 128;
const RING_BUF_FFTS: usize = 256;
const SHAZAM_MAGIC_1: u32 = 0xCAFE_2580;
const SHAZAM_MAGIC_2: u32 = 0x9411_9C00;
const SHAZAM_FIXED_VAL: u32 = (15 << 19) + 0x4_0000;
const SAMPLE_RATE_16K_ID: u32 = 3;
const OUTER_TLV_TAG: u32 = 0x4000_0000;
const BAND_TLV_BASE: u32 = 0x6003_0040;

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

struct FreqPeak {
    fft_pass_number: u32,
    peak_magnitude: u16,
    corrected_peak_freq_bin: u16,
}

fn band_for_bin(bin_hz: f32) -> Option<usize> {
    if (250.0..520.0).contains(&bin_hz) {
        Some(0)
    } else if (520.0..1450.0).contains(&bin_hz) {
        Some(1)
    } else if (1450.0..3500.0).contains(&bin_hz) {
        Some(2)
    } else if (3500.0..5500.0).contains(&bin_hz) {
        Some(3)
    } else {
        None
    }
}

fn spread_last_fft(spread_buf: &mut [Vec<f32>], spread_pos: usize, raw_mag: &[f32]) {
    let cur = spread_pos % RING_BUF_FFTS;
    let frame = &mut spread_buf[cur];
    frame.copy_from_slice(raw_mag);

    // Frequency-axis max filter over +0..+2 bins.
    for bin in 0..SHAZAM_FFT_BINS.saturating_sub(2) {
        frame[bin] = frame[bin].max(frame[bin + 1]).max(frame[bin + 2]);
    }

    // Time-axis spread back into passes -1, -3, -6.
    for offset in [1_usize, 3, 6] {
        let target = (spread_pos + RING_BUF_FFTS - offset) % RING_BUF_FFTS;
        for bin in 0..SHAZAM_FFT_BINS {
            let v = spread_buf[cur][bin];
            if v > spread_buf[target][bin] {
                spread_buf[target][bin] = v;
            }
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn recognize_peaks_at(
    fft_buf: &[Vec<f32>],
    spread_buf: &[Vec<f32>],
    fft_pass: usize,
    bands: &mut [Vec<FreqPeak>; 4],
) {
    let f46 = (fft_pass + RING_BUF_FFTS - 46) % RING_BUF_FFTS;
    let s49 = (fft_pass + RING_BUF_FFTS - 49) % RING_BUF_FFTS;
    let other_offsets: [usize; 14] = [
        53, 45, 165, 172, 179, 186, 193, 200, 214, 221, 228, 235, 242, 249,
    ];
    let neighbor_bins: [isize; 8] = [-10, -7, -4, -3, 1, 2, 5, 8];

    for bin in 10..(SHAZAM_FFT_BINS - 10) {
        let mag = fft_buf[f46][bin];
        if mag < (1.0 / 64.0) {
            continue;
        }
        if mag < spread_buf[s49][bin] {
            continue;
        }

        let mut is_max = true;
        for &nb in &neighbor_bins {
            let idx = bin.wrapping_add_signed(nb);
            if idx < SHAZAM_FFT_BINS && mag < spread_buf[s49][idx] {
                is_max = false;
                break;
            }
        }
        if !is_max {
            continue;
        }

        for &off in &other_offsets {
            let row = (fft_pass + RING_BUF_FFTS - off) % RING_BUF_FFTS;
            if mag < spread_buf[row][bin] {
                is_max = false;
                break;
            }
        }
        if !is_max {
            continue;
        }

        let hz = (bin as f32 * 16_000.0) / SHAZAM_FFT_SIZE as f32;
        let Some(band_idx) = band_for_bin(hz) else {
            continue;
        };

        let log_mag = mag.max(1.0 / 64.0).ln().mul_add(1477.3, 6144.0);
        let mag_before = fft_buf[f46][bin - 1]
            .max(1.0 / 64.0)
            .ln()
            .mul_add(1477.3, 6144.0);
        let mag_after = fft_buf[f46][bin + 1]
            .max(1.0 / 64.0)
            .ln()
            .mul_add(1477.3, 6144.0);
        let denom = (2.0 * log_mag - mag_before - mag_after).max(1.0e-6);
        let variation = (mag_after - mag_before) * 0.5 / denom;
        let corrected_bin =
            ((bin as f32 * 64.0) + variation * 64.0).clamp(0.0, f32::from(u16::MAX)) as u16;
        let peak_mag = log_mag.clamp(0.0, f32::from(u16::MAX)) as u16;

        bands[band_idx].push(FreqPeak {
            fft_pass_number: u32::try_from(fft_pass.saturating_sub(46)).unwrap_or(0),
            peak_magnitude: peak_mag,
            corrected_peak_freq_bin: corrected_bin,
        });
    }
}

fn encode_band_peaks(peaks: &[FreqPeak]) -> Vec<u8> {
    let mut out = Vec::with_capacity(peaks.len() * 5);
    let mut last_pass: u32 = 0;
    for p in peaks {
        let delta = p.fft_pass_number.saturating_sub(last_pass);
        if delta >= 255 {
            out.push(0xFF);
            out.extend_from_slice(&p.fft_pass_number.to_le_bytes());
        } else {
            out.push(u8::try_from(delta).unwrap_or(0));
        }
        out.extend_from_slice(&p.peak_magnitude.to_le_bytes());
        out.extend_from_slice(&p.corrected_peak_freq_bin.to_le_bytes());
        last_pass = p.fft_pass_number;
    }
    out
}

/// Generates a `SongRec`/`shazamio_core`-compatible Shazam signature URI
/// (`data:audio/vnd.shazam.sig;base64,...`) using a 2048-point Hanning FFT,
/// time/frequency peak spreading, and `0x6003_0040` TLV band packing.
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

    let mut complex_buf = vec![Complex::new(0.0_f32, 0.0_f32); SHAZAM_FFT_SIZE];
    let mut mag_buf = vec![0.0_f32; SHAZAM_FFT_BINS];
    let mut fft_ring = vec![vec![0.0_f32; SHAZAM_FFT_BINS]; RING_BUF_FFTS];
    let mut spread_ring = vec![vec![0.0_f32; SHAZAM_FFT_BINS]; RING_BUF_FFTS];
    let mut bands: [Vec<FreqPeak>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];

    let num_passes = samples_16k.len().saturating_sub(SHAZAM_FFT_SIZE) / SHAZAM_HOP_SIZE;
    for pass in 0..num_passes {
        let start = pass * SHAZAM_HOP_SIZE;
        for (i, slot) in complex_buf.iter_mut().enumerate() {
            *slot = Complex::new(f32::from(samples_16k[start + i]) * hann[i], 0.0);
        }
        fft.process(&mut complex_buf);

        let scale = 1.0 / 131_072.0_f32;
        for (bin, dst) in mag_buf.iter_mut().enumerate() {
            let c = complex_buf[bin];
            *dst = (c.re.mul_add(c.re, c.im * c.im) * scale).max(1.0e-10);
        }

        let ring_idx = pass % RING_BUF_FFTS;
        fft_ring[ring_idx].copy_from_slice(&mag_buf);
        spread_last_fft(&mut spread_ring, pass, &mag_buf);
        if pass >= 46 {
            recognize_peaks_at(&fft_ring, &spread_ring, pass, &mut bands);
        }
    }

    // Serialize inner per-band TLV blocks (`0x6003_0040 + band_id`).
    let mut inner_tlvs = Vec::new();
    for (band_id, peaks) in bands.iter().enumerate() {
        if peaks.is_empty() {
            continue;
        }
        let body = encode_band_peaks(peaks);
        let tag = BAND_TLV_BASE + u32::try_from(band_id).unwrap_or(0);
        let len_u32 = u32::try_from(body.len()).unwrap_or(0);
        inner_tlvs.extend_from_slice(&tag.to_le_bytes());
        inner_tlvs.extend_from_slice(&len_u32.to_le_bytes());
        inner_tlvs.extend_from_slice(&body);
        let pad = (4 - (body.len() % 4)) % 4;
        inner_tlvs.resize(inner_tlvs.len() + pad, 0);
    }

    // Outer container TLV (`0x4000_0000`) + 48-byte RawSignatureHeader.
    let size_minus_header = u32::try_from(inner_tlvs.len() + 8).unwrap_or(0);
    let num_samples_field = u32::try_from(samples_16k.len())
        .unwrap_or(u32::MAX)
        .saturating_add(3840);

    let mut sig = Vec::with_capacity(56 + inner_tlvs.len());
    sig.extend_from_slice(&SHAZAM_MAGIC_1.to_le_bytes()); // 0..4
    sig.extend_from_slice(&0_u32.to_le_bytes()); // 4..8 CRC32 placeholder
    sig.extend_from_slice(&size_minus_header.to_le_bytes()); // 8..12
    sig.extend_from_slice(&SHAZAM_MAGIC_2.to_le_bytes()); // 12..16
    sig.extend_from_slice(&[0_u8; 12]); // 16..28
    sig.extend_from_slice(&(SAMPLE_RATE_16K_ID << 27).to_le_bytes()); // 28..32
    sig.extend_from_slice(&[0_u8; 8]); // 32..40
    sig.extend_from_slice(&num_samples_field.to_le_bytes()); // 40..44
    sig.extend_from_slice(&SHAZAM_FIXED_VAL.to_le_bytes()); // 44..48
    sig.extend_from_slice(&OUTER_TLV_TAG.to_le_bytes()); // 48..52
    sig.extend_from_slice(&size_minus_header.to_le_bytes()); // 52..56
    sig.extend_from_slice(&inner_tlvs);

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
    let target_visual_sig = crate::display::assets::perceptual_hash_8x8(&bytes);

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
                    crate::display::assets::perceptual_hash_8x8(&existing_bytes),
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
        use base64::engine::general_purpose::STANDARD as B64;
        use base64::Engine;
        let samples: Vec<i16> = (0..64_000_usize)
            .map(|i| {
                #[allow(clippy::cast_precision_loss)]
                let t = i as f32 / 16_000.0;
                #[allow(clippy::cast_possible_truncation)]
                let v = ((t * 440.0 * std::f32::consts::TAU).sin()
                    + (t * 2000.0 * std::f32::consts::TAU).sin())
                    * 10_000.0;
                #[allow(clippy::cast_possible_truncation)]
                let sample = v as i16;
                sample
            })
            .collect();
        let uri = build_signature_uri(&samples);
        let b64 = uri
            .strip_prefix("data:audio/vnd.shazam.sig;base64,")
            .expect("missing prefix");
        let raw = B64.decode(b64).expect("invalid base64");
        assert!(raw.len() >= 56);
        assert_eq!(
            u32::from_le_bytes(raw[0..4].try_into().unwrap()),
            0xCAFE_2580
        );
        assert_eq!(
            u32::from_le_bytes(raw[12..16].try_into().unwrap()),
            0x9411_9C00
        );
        assert_eq!(
            u32::from_le_bytes(raw[28..32].try_into().unwrap()),
            0x1800_0000
        );
        assert_eq!(
            u32::from_le_bytes(raw[40..44].try_into().unwrap()),
            64_000 + 3_840
        );
        assert_eq!(
            u32::from_le_bytes(raw[44..48].try_into().unwrap()),
            0x007C_0000
        );
        assert_eq!(
            u32::from_le_bytes(raw[48..52].try_into().unwrap()),
            0x4000_0000
        );
    }

    #[test]
    fn detects_dns_error_text() {
        assert!(is_network_error("failed to resolve host"));
        assert!(!is_network_error("HTTP 500 internal error"));
    }
}
