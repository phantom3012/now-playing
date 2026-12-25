//! Standalone native Rust recognition loop (1:1 port of Python `main.py`).
//!
//! Used when running `now-playing-rs --standalone`:
//! - Continuous `48000 Hz` ALSA capture via [`AudioEngine`].
//! - Streams live RMS at ~30 Hz straight into the renderer channel.
//! - Exact `main.py` state machine:
//!   - 3s ML scan -> `"Listening to room..."` -> 3s verification pass
//!   - Shazam recognition (`max_retries = 3`, `4.0s` fresh-audio wait on retries)
//!   - `"Now Playing"` (2s) -> cover download (SHA-256 dedup) -> `Track` (10s hold)
//!   - 2-strike ML miss buffer -> `Clock`
//!   - 3s cooldown between recognition cycles.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use tracing::{info, warn};

use crate::audio::engine::{self as audio, AudioEngine};
use crate::audio::ml::MusicDetector;
use crate::audio::shazam;
use crate::common::protocol::DisplayMessage;

const MAX_RETRIES: u32 = 3;
const RETRY_FRESH_AUDIO_S: f32 = 4.0;
const ML_SAMPLE_S: f32 = 4.0;
const NOW_PLAYING_BRIDGE_S: u64 = 2;
const ACTIVE_HOLD_S: u64 = 10;
const LOOP_COOLDOWN_S: u64 = 3;

/// Spawns the standalone native audio/ML/Shazam threads feeding `tx`.
pub fn spawn_standalone_backend(
    repo_root: PathBuf,
    mic_gain: f32,
    yamnet_threshold: f32,
    tx: Sender<DisplayMessage>,
    shutdown: &Arc<AtomicBool>,
) -> AudioEngine {
    let audio = AudioEngine::start_with_gain(mic_gain);

    // 1. Live RMS streamer (~30 Hz) directly into the renderer channel.
    let audio_rms = audio.clone();
    let tx_rms = tx.clone();
    let stop_rms = Arc::clone(shutdown);
    thread::Builder::new()
        .name("rms-stream".to_owned())
        .spawn(move || {
            while !stop_rms.load(Ordering::Relaxed) {
                let _ = tx_rms.send(DisplayMessage::Rms {
                    level: audio_rms.current_rms(),
                });
                thread::sleep(Duration::from_millis(33));
            }
        })
        .ok();

    // 2. Recognition loop matching Python `NowPlayingApp::_recognition_loop`.
    let audio_rec = audio.clone();
    let stop_rec = Arc::clone(shutdown);
    thread::Builder::new()
        .name("recognition-loop".to_owned())
        .spawn(move || recognition_loop(&repo_root, yamnet_threshold, &audio_rec, &tx, &stop_rec))
        .ok();

    audio
}

fn send_status(tx: &Sender<DisplayMessage>, message: &str, fade: bool) {
    let _ = tx.send(DisplayMessage::Status {
        message: message.to_owned(),
        fade,
    });
}

fn sleep_interruptible(seconds: f32, shutdown: &AtomicBool) -> bool {
    let total = Duration::from_secs_f32(seconds.max(0.0));
    let step = Duration::from_millis(100);
    let mut waited = Duration::ZERO;
    while waited < total {
        if shutdown.load(Ordering::Relaxed) {
            return true;
        }
        let chunk = step.min(total.saturating_sub(waited));
        thread::sleep(chunk);
        waited += chunk;
    }
    shutdown.load(Ordering::Relaxed)
}

fn recognition_loop(
    repo_root: &Path,
    yamnet_threshold: f32,
    audio: &AudioEngine,
    tx: &Sender<DisplayMessage>,
    shutdown: &AtomicBool,
) {
    let ml_dir = repo_root.join("ml-model");
    let cache_dir = repo_root.join("album_cache");
    let detector = MusicDetector::load_with_threshold(&ml_dir, yamnet_threshold);

    let mut first_song_found = false;
    let mut ml_miss_count: u32 = 0;
    let mut current_title = String::new();
    let mut current_artist = String::new();

    let _ = tx.send(DisplayMessage::Clock);

    while !shutdown.load(Ordering::Relaxed) {
        if sleep_interruptible(ML_SAMPLE_S, shutdown) {
            break;
        }
        let pcm_48k = audio.latest_samples(ML_SAMPLE_S);
        let audio_16k = audio::downsample_48k_to_16k(&pcm_48k);
        let is_music = detector.is_music_playing(&audio_16k);

        if is_music {
            ml_miss_count = 0;
            if !first_song_found {
                send_status(tx, "Listening to room...", true);
            }
            if sleep_interruptible(ML_SAMPLE_S, shutdown) {
                break;
            }
            let verify_48k = audio.latest_samples(ML_SAMPLE_S);
            let verify_16k = audio::downsample_48k_to_16k(&verify_48k);

            if detector.is_music_playing(&verify_16k) {
                info!("Music confirmed! Double-dipping verification audio for Shazam try 0...");
                if let Some(track) = recognize_with_retries(
                    repo_root,
                    audio,
                    tx,
                    first_song_found,
                    Some(&verify_16k),
                    shutdown,
                ) {
                    if !first_song_found {
                        send_status(tx, "Now Playing", true);
                        #[allow(clippy::cast_precision_loss)]
                        if sleep_interruptible(NOW_PLAYING_BRIDGE_S as f32, shutdown) {
                            break;
                        }
                    }
                    if track.title != current_title || track.artist != current_artist {
                        let cover_path = track.image_url.as_deref().and_then(|url| {
                            shazam::cache_cover_art(url, &cache_dir, &track.artist, &track.album)
                                .ok()
                                .flatten()
                        });
                        info!(title = %track.title, artist = %track.artist, "Matched track");
                        write_now_playing_json(repo_root, &track);
                        let _ = tx.send(DisplayMessage::Track {
                            title: track.title.clone(),
                            artist: track.artist.clone(),
                            album: track.album,
                            release_year: track.release_year,
                            cover_art_path: cover_path.map(|p| p.to_string_lossy().into_owned()),
                            theme: track.theme,
                        });
                        current_title = track.title;
                        current_artist = track.artist;
                        first_song_found = true;
                    }
                    #[allow(clippy::cast_precision_loss)]
                    if sleep_interruptible(ACTIVE_HOLD_S as f32, shutdown) {
                        break;
                    }
                } else {
                    clear_track(
                        tx,
                        &mut first_song_found,
                        &mut ml_miss_count,
                        &mut current_title,
                        &mut current_artist,
                    );
                }
            } else {
                handle_miss(
                    tx,
                    &mut first_song_found,
                    &mut ml_miss_count,
                    &mut current_title,
                    &mut current_artist,
                );
            }
        } else {
            handle_miss(
                tx,
                &mut first_song_found,
                &mut ml_miss_count,
                &mut current_title,
                &mut current_artist,
            );
        }

        #[allow(clippy::cast_precision_loss)]
        if sleep_interruptible(LOOP_COOLDOWN_S as f32, shutdown) {
            break;
        }
    }
}

fn clear_refreshing(tx: &Sender<DisplayMessage>) {
    let _ = tx.send(DisplayMessage::Refreshing {
        active: false,
        retry_text: String::new(),
    });
}

fn push_retry_status(
    tx: &Sender<DisplayMessage>,
    showing_track: bool,
    retry_count: u32,
    msg: &str,
) {
    if showing_track {
        let _ = tx.send(DisplayMessage::Refreshing {
            active: true,
            retry_text: retry_count.to_string(),
        });
    } else {
        send_status(tx, msg, false);
    }
}

fn recognize_with_retries(
    repo_root: &Path,
    audio: &AudioEngine,
    tx: &Sender<DisplayMessage>,
    showing_track: bool,
    pre_recorded_16k: Option<&[f32]>,
    shutdown: &AtomicBool,
) -> Option<shazam::RecognizedTrack> {
    let mut retry_count: u32 = 0;

    while retry_count <= MAX_RETRIES && !shutdown.load(Ordering::Relaxed) {
        let samples_i16 = if retry_count == 0 {
            if let Some(pre) = pre_recorded_16k {
                audio::f32_to_i16(pre)
            } else {
                let pcm_48k = audio.latest_samples(8.0);
                let audio_16k = audio::downsample_48k_to_16k(&pcm_48k);
                audio::f32_to_i16(&audio_16k)
            }
        } else {
            if sleep_interruptible(RETRY_FRESH_AUDIO_S, shutdown) {
                clear_refreshing(tx);
                return None;
            }
            let pcm_48k = audio.latest_samples(8.0);
            let audio_16k = audio::downsample_48k_to_16k(&pcm_48k);
            audio::f32_to_i16(&audio_16k)
        };

        if samples_i16.is_empty() {
            write_error_json(repo_root, "Mic Error");
            if retry_count >= MAX_RETRIES {
                if !showing_track {
                    send_status(
                        tx,
                        &format!("Microphone Error. Stopping after {MAX_RETRIES} retries."),
                        false,
                    );
                }
                clear_refreshing(tx);
                return None;
            }
            retry_count += 1;
            let msg = format!("Microphone Error. Retrying... ({retry_count}/{MAX_RETRIES})");
            push_retry_status(tx, showing_track, retry_count, &msg);
            if sleep_interruptible(1.0, shutdown) {
                clear_refreshing(tx);
                return None;
            }
            continue;
        }

        match shazam::recognize_samples(&samples_i16) {
            Ok(Some(track)) => {
                clear_refreshing(tx);
                return Some(track);
            }
            Ok(None) => {
                write_error_json(repo_root, "Not Recognized");
                if retry_count >= MAX_RETRIES {
                    if !showing_track {
                        send_status(
                            tx,
                            &format!("Nothing recognized after {MAX_RETRIES} retries."),
                            false,
                        );
                    }
                    clear_refreshing(tx);
                    return None;
                }
                retry_count += 1;
                let msg = format!("Nothing recognized, retrying... ({retry_count}/{MAX_RETRIES})");
                push_retry_status(tx, showing_track, retry_count, &msg);
            }
            Err(err) => {
                let err_str = err.to_string();
                warn!(error = %err_str, "Shazam recognition error");
                write_error_json(repo_root, &err_str);
                let sub = if shazam::is_network_error(&err_str) {
                    "\nNo internet connection"
                } else {
                    ""
                };
                if retry_count >= MAX_RETRIES {
                    if !showing_track {
                        send_status(
                            tx,
                            &format!("Error! Stopping after {MAX_RETRIES} retries.{sub}"),
                            false,
                        );
                    }
                    clear_refreshing(tx);
                    return None;
                }
                retry_count += 1;
                let msg = format!("Error! Retrying... ({retry_count}/{MAX_RETRIES}){sub}");
                push_retry_status(tx, showing_track, retry_count, &msg);
                if sleep_interruptible(1.0, shutdown) {
                    clear_refreshing(tx);
                    return None;
                }
            }
        }
    }

    clear_refreshing(tx);
    None
}

fn handle_miss(
    tx: &Sender<DisplayMessage>,
    first_song_found: &mut bool,
    ml_miss_count: &mut u32,
    current_title: &mut String,
    current_artist: &mut String,
) {
    if *first_song_found {
        *ml_miss_count += 1;
        if *ml_miss_count >= 2 {
            clear_track(
                tx,
                first_song_found,
                ml_miss_count,
                current_title,
                current_artist,
            );
        }
    } else {
        clear_track(
            tx,
            first_song_found,
            ml_miss_count,
            current_title,
            current_artist,
        );
    }
}

fn clear_track(
    tx: &Sender<DisplayMessage>,
    first_song_found: &mut bool,
    ml_miss_count: &mut u32,
    current_title: &mut String,
    current_artist: &mut String,
) {
    *first_song_found = false;
    *ml_miss_count = 0;
    current_title.clear();
    current_artist.clear();
    let _ = tx.send(DisplayMessage::Clock);
}

fn write_now_playing_json(repo_root: &Path, track: &shazam::RecognizedTrack) {
    let dump = serde_json::json!({
        "is_recognized": true,
        "title": track.title,
        "artist": track.artist,
        "album": track.album,
        "release_year": track.release_year,
        "image_url": track.image_url,
    });
    let _ = std::fs::write(
        repo_root.join("now_playing.json"),
        serde_json::to_string_pretty(&dump).unwrap_or_default(),
    );
}

fn write_error_json(repo_root: &Path, error: &str) {
    let dump = serde_json::json!({
        "is_recognized": false,
        "error": error,
    });
    let _ = std::fs::write(
        repo_root.join("now_playing.json"),
        serde_json::to_string_pretty(&dump).unwrap_or_default(),
    );
}
