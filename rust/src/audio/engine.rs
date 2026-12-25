//! Phase 2 continuous audio capture and single 3:1 downsampling.
//!
//! Captures strictly at `48000 Hz`, 1ch mono, `S16_LE` (required by the Pi 3B's
//! C-Media USB microphone at `plughw:1,0`), applies Python-matched
//! `software_gain = 1.8`, computes normalized audio-reactive RMS (`0.0..=1.0`),
//! and maintains an 12-second ring buffer. Both `YAMNet` (`ml.rs`) and Shazam
//! (`shazam.rs`) share the single [`downsample_48k_to_16k`] helper.

use std::collections::VecDeque;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use tracing::{info, warn};

/// Native capture rate supported by the C-Media USB `PnP` Sound Device.
pub const CAPTURE_RATE_HZ: u32 = 48_000;
/// Exact software gain matched to Python's `NowPlayingRecognizer(software_gain=1.8)`.
#[allow(dead_code)]
pub const SOFTWARE_GAIN: f32 = 1.8;
/// Seconds retained in the continuous ring buffer.
pub const RING_SECONDS: usize = 12;
/// Maximum number of `i16` samples kept in the ring buffer (`12s * 48kHz`).
const MAX_RING_SAMPLES: usize = (CAPTURE_RATE_HZ as usize) * RING_SECONDS;
/// Chunk size read per iteration (`0.05s` @ `48kHz` = 2400 samples = 4800 bytes).
const CHUNK_SAMPLES: usize = 2_400;

/// Thread-safe handle to the continuous microphone ring buffer and live RMS.
#[derive(Clone)]
pub struct AudioEngine {
    ring: Arc<Mutex<VecDeque<i16>>>,
    rms_bits: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
}

impl AudioEngine {
    /// Starts background `48000 Hz` capture with an explicit software `mic_gain`.
    pub fn start_with_gain(mic_gain: f32) -> Self {
        let gain = mic_gain.clamp(0.1, 6.0);
        let device = auto_detect_alsa_mic();
        let ring = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_RING_SAMPLES)));
        let rms_bits = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        let stop = Arc::new(AtomicBool::new(false));

        let ring_t = Arc::clone(&ring);
        let rms_t = Arc::clone(&rms_bits);
        let stop_t = Arc::clone(&stop);

        thread::Builder::new()
            .name("audio-capture".to_owned())
            .spawn(move || capture_loop(&device, gain, &ring_t, &rms_t, &stop_t))
            .ok();

        Self {
            ring,
            rms_bits,
            stop,
        }
    }

    /// Returns the latest normalized audio-reactive RMS (`0.0..=1.0`).
    pub fn current_rms(&self) -> f32 {
        f32::from_bits(self.rms_bits.load(Ordering::Relaxed))
    }

    /// Copies the latest `seconds` of `48000 Hz` PCM samples from the ring buffer.
    pub fn latest_samples(&self, seconds: f32) -> Vec<i16> {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let needed = ((f64::from(CAPTURE_RATE_HZ) * f64::from(seconds.max(0.1))).round() as usize)
            .min(MAX_RING_SAMPLES);
        let Ok(guard) = self.ring.lock() else {
            return Vec::new();
        };
        let len = guard.len();
        if len <= needed {
            return guard.iter().copied().collect();
        }
        guard.iter().skip(len - needed).copied().collect()
    }

    /// Signals the background capture thread to terminate cleanly.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Auto-detects the first USB ALSA capture card (``plughw:X,Y``), falling back to `default`.
pub fn auto_detect_alsa_mic() -> String {
    let Ok(output) = Command::new("arecord").arg("-l").output() else {
        warn!("failed to execute arecord -l; falling back to ALSA 'default'");
        return "default".to_owned();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut fallback: Option<String> = None;

    for line in text.lines() {
        if let Some(hw) = parse_arecord_card_line(line) {
            if line.contains("USB") || line.contains("Microphone") || line.contains("Mic") {
                info!(device = %hw, "Auto-selected native ALSA USB microphone");
                return hw;
            }
            if fallback.is_none() {
                fallback = Some(hw);
            }
        }
    }

    fallback.unwrap_or_else(|| "default".to_owned())
}

fn parse_arecord_card_line(line: &str) -> Option<String> {
    let card_part = line.split("card ").nth(1)?;
    let card = card_part.split(':').next()?.trim();
    let dev_part = line.split("device ").nth(1)?;
    let dev = dev_part.split(':').next()?.trim();
    if card.is_empty() || dev.is_empty() {
        return None;
    }
    Some(format!("plughw:{card},{dev}"))
}

/// Computes normalized RMS matching Python's `audio_engine.py:183`:
/// `min(1.0, max(0.0, rms - 0.004) * 30.0)`.
pub fn normalized_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s);
            v * v
        })
        .sum();
    #[allow(clippy::cast_precision_loss)]
    let count = samples.len() as f64;
    #[allow(clippy::cast_possible_truncation)]
    let rms = ((sum_sq / count).sqrt() / 32_768.0) as f32;
    ((rms - 0.004).max(0.0) * 30.0).clamp(0.0, 1.0)
}

/// Resamples `i16` PCM at any `sample_rate` to normalized `16000 Hz` `f32` (`-1.0..=1.0`).
///
/// Uses exact integer block-averaging when `sample_rate % 16000 == 0` (so `48000 Hz`
/// takes the zero-overhead 3:1 path), and falls back to 1D linear interpolation for
/// non-integer rates (e.g. `44100 Hz`), matching Python `music_detector.py:_resample`.
#[allow(dead_code)]
pub fn resample_to_16k(pcm: &[i16], sample_rate: u32) -> Vec<f32> {
    const TARGET: u32 = 16_000;
    if pcm.is_empty() {
        return Vec::new();
    }
    if sample_rate == TARGET {
        return pcm.iter().map(|&s| f32::from(s) / 32_768.0).collect();
    }
    if sample_rate == CAPTURE_RATE_HZ {
        return downsample_48k_to_16k(pcm);
    }
    if sample_rate > TARGET && sample_rate.is_multiple_of(TARGET) {
        let factor = (sample_rate / TARGET) as usize;
        let out_len = pcm.len() / factor;
        let mut out = Vec::with_capacity(out_len);
        for chunk in pcm.chunks_exact(factor) {
            let sum: f32 = chunk.iter().map(|&s| f32::from(s)).sum();
            #[allow(clippy::cast_precision_loss)]
            out.push(sum / (factor as f32 * 32_768.0));
        }
        return out;
    }
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let out_len =
        ((pcm.len() as f64 * f64::from(TARGET)) / f64::from(sample_rate.max(1))).floor() as usize;
    if out_len == 0 {
        return Vec::new();
    }
    let last_src = pcm.len().saturating_sub(1);
    #[allow(clippy::cast_precision_loss)]
    let step = last_src as f64 / (out_len.saturating_sub(1).max(1) as f64);
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        #[allow(clippy::cast_precision_loss)]
        let pos = i as f64 * step;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lo = (pos.floor() as usize).min(last_src);
        let hi = (lo + 1).min(last_src);
        #[allow(clippy::cast_possible_truncation)]
        let frac = (pos - pos.floor()) as f32;
        let a = f32::from(pcm[lo]);
        let b = f32::from(pcm[hi]);
        out.push((a + (b - a) * frac) / 32_768.0);
    }
    out
}

/// Single 3:1 integer block-average downsample from `48000 Hz` `i16` PCM
/// to normalized `16000 Hz` `f32` (`-1.0..=1.0`), shared by `YAMNet` and Shazam.
pub fn downsample_48k_to_16k(pcm_48k: &[i16]) -> Vec<f32> {
    let chunks = pcm_48k.as_chunks::<3>().0.iter();
    let mut out = Vec::with_capacity(chunks.len());
    for &c in chunks {
        let sum = f32::from(c[0]) + f32::from(c[1]) + f32::from(c[2]);
        out.push(sum / (3.0 * 32_768.0));
    }
    out
}

/// Converts normalized `f32` samples (`-1.0..=1.0`) back to `i16` for fingerprinting.
#[allow(clippy::cast_possible_truncation)]
pub fn f32_to_i16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|&v| (v.clamp(-1.0, 1.0) * 32_767.0).round() as i16)
        .collect()
}

fn capture_loop(
    device: &str,
    software_gain: f32,
    ring: &Arc<Mutex<VecDeque<i16>>>,
    rms_bits: &Arc<AtomicU32>,
    stop: &Arc<AtomicBool>,
) {
    let mut raw_buf = vec![0_u8; CHUNK_SAMPLES * 2];
    let mut gain_samples = Vec::with_capacity(CHUNK_SAMPLES);

    while !stop.load(Ordering::Relaxed) {
        let child = Command::new("arecord")
            .args([
                "-D", device, "-f", "S16_LE", "-r", "48000", "-c", "1", "-t", "raw", "-q",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();

        let Ok(mut proc_handle) = child else {
            warn!(device, "failed to spawn arecord; retrying in 1s");
            thread::sleep(Duration::from_secs(1));
            continue;
        };

        if let Some(mut stdout) = proc_handle.stdout.take() {
            while !stop.load(Ordering::Relaxed) {
                if stdout.read_exact(&mut raw_buf).is_err() {
                    break;
                }
                gain_samples.clear();
                for &pair in raw_buf.as_chunks::<2>().0 {
                    let s = i16::from_le_bytes([pair[0], pair[1]]);
                    #[allow(clippy::cast_possible_truncation)]
                    let boosted = (f32::from(s) * software_gain).clamp(-32_768.0, 32_767.0) as i16;
                    gain_samples.push(boosted);
                }

                let rms = normalized_rms(&gain_samples);
                rms_bits.store(rms.to_bits(), Ordering::Relaxed);

                if let Ok(mut guard) = ring.lock() {
                    for &s in &gain_samples {
                        guard.push_back(s);
                    }
                    while guard.len() > MAX_RING_SAMPLES {
                        guard.pop_front();
                    }
                }
            }
        }

        let _ = proc_handle.kill();
        let _ = proc_handle.wait();
        if !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{downsample_48k_to_16k, normalized_rms, parse_arecord_card_line, resample_to_16k};

    #[test]
    fn parses_arecord_usb_line() {
        let line = "card 1: Device [USB `PnP` Sound Device], device 0: USB Audio [USB Audio]";
        assert_eq!(parse_arecord_card_line(line), Some("plughw:1,0".to_owned()));
    }

    #[test]
    fn downsamples_exact_3_to_1() {
        let input = vec![0_i16, 16_384, 32_767, -16_384, -16_384, -16_384, 100];
        let out = downsample_48k_to_16k(&input);
        assert_eq!(out.len(), 2);
        assert!((out[0] - 0.5).abs() < 0.001);
        assert!((out[1] - (-0.5)).abs() < 0.001);
    }

    #[test]
    fn silence_gives_zero_rms() {
        assert!((normalized_rms(&[0_i16; 256]) - 0.0).abs() < f32::EPSILON);
    }

    #[test]
    fn resamples_44k_linear_fallback() {
        let input: Vec<i16> = (0..441_i16).map(|i| i * 50).collect();
        let out = resample_to_16k(&input, 44_100);
        assert_eq!(out.len(), 160);
        assert!(out[0].abs() < 0.001);
        assert!(out[159] > 0.6);
    }
}
