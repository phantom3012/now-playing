# Python API Reference (`v1.0.0-python` / Hybrid IPC)

Lightweight API documentation generated automatically from Python module, class, and function docstrings using Python's built-in `ast` module (no Sphinx required).

## `python/audio/__init__.py`


## `python/audio/audio_engine.py`

### class `NowPlayingRecognizer`

- `def __init__(self, record_seconds, software_gain)` — Initializes the ML Detector, Shazam client, and Native ALSA Hardware.
- `def _mic_reader_loop(self)` — Continuously reads 48kHz mono PCM from a single arecord stream into a ring buffer.
- `def _auto_detect_alsa_mic(self)` — Scans native Linux ALSA devices for a USB microphone.
- `def _record_raw_audio(self, seconds, target_rate)` — Slices the latest `seconds` of audio from the persistent ring buffer.
- `def _convert_to_wav_bytes(self, raw_audio, rate)` — Wraps raw PCM audio bytes into a standard RIFF/WAV format byte container.
- `async def check_for_music(self)` — Silently captures a short sample to locally check for music presence.
- `async def recognize_song(self, max_retries, status_callback, pre_recorded_audio, pre_recorded_rate)` — Runs the active Shazam cloud recognition procedure with on-demand fresh recording.
- `def close(self)` — Cleanly shuts down the persistent audio stream.


## `python/audio/audio_utils.py`

- `def silence_alsa_errors()` — Globally silences all C-level ALSA/PortAudio warning logs (underruns, JACK server errors, etc.).
- `def force_utf8_console()` — Forces the console to use UTF-8 and silences underlying ALSA errors.
- `def parse_shazam_metadata(shazam_dict)` — Extracts critical UI strings, image URLs, and the raw payload for joe_colors.
- `def dump_metadata_json(song_dict, filepath)` — Saves the JSON output for caching or external debugging.
- `def save_debug_wav(raw_audio, rate, filepath)` — Saves raw PCM bytes as a standard WAV file for mic debugging.

## `python/audio/music_detector.py`

### class `MusicDetector`

- `def __init__(self)` — Initializes the YAMNet TensorFlow Lite model for local audio classification.
- `def _load_music_classes(self, csv_path)` — Loads and filters target music-related class IDs from YAMNet metadata.
- `def _pcm_to_float32(self, raw_audio_bytes)` — Parses a raw 16-bit PCM buffer into a normalized float32 array (-1.0 to 1.0).
- `def _resample(self, audio_data, sample_rate, target_rate)` — Resamples the audio to target_rate.
- `def _run_inference(self, audio_data)` — Shapes the audio to the interpreter's expected input, runs inference,
- `def is_music_playing(self, raw_audio_bytes, sample_rate)` — Runs feed-forward inference on 1D PCM float32 arrays to spot target frequencies.


## `python/common/__init__.py`


## `python/common/logger_utils.py`

- `def success(self, message)` — Custom log level method injected into the native Logger class.
- `def get_logger(name)` — Helper function to fetch a named native logger instance.

## `python/common/paths.py`


## `python/display/__init__.py`


## `python/display/album_sleeve.py`

### class `AlbumSleeveDisplay`
> Default engine: the album art is shown as a flat sleeve with a spinning

- `def _init_engine_state(self)` — Album-sleeve-specific surfaces not present in the base.
- `def _build_art_surfaces(self, song_dict, raw_track, scaled_art, art_size)` — Builds the rounded album-art sleeve plus the smaller peeking record.
- `def _reset_art_surfaces(self)` — Clears all sleeve/record surfaces when no art is available.
- `def _draw_artwork(self, art_x, art_y, art_size)` — Draws the peeking spinning record behind the flat album-art sleeve.


## `python/display/display_base.py`

### class `BaseNowPlayingDisplay`
> Shared foundation for the Now Playing display engines.

- `def __init__(self, width, height, fullscreen)` — Initializes the Pygame display engine and all shared state.
- `def _pygame_init(self)` — Initializes the Pygame subsystems the app uses. Fonts only — the app
- `def _build_glow_base(self)` — Produces the cached radial glow surface. Default: shared utils version.
- `def _init_engine_state(self)` — Hook for subclass-specific attribute setup. Default: nothing.
- `def _init_display(self, fullscreen)` — Configures the Pygame display window with SCALED hardware acceleration.
- `def _init_fonts(self)` — Loads and scales fonts dynamically based on current display resolution.
- `def set_refreshing(self, is_refreshing, retry_text)` — Toggles the subtle top-right loading spinner for active background scans.
- `def _trigger_fade(self, next_state, next_msg, next_song)` — Takes a flat snapshot of the current screen to optimize the fade-out process.
- `def set_clock(self)` — Updates the state to the clock screensaver and triggers a fade.
- `def set_status(self, message, fade)` — Updates the idle status message and triggers a fade if changed.
- `def update_song(self, song_dict)` — Queues a fade to the new song.
- `def _render_startup_overlay(self)` — Pre-renders the static startup screen to the cache.
- `def _render_idle_overlay(self)` — Pre-renders the static idle/status screen to the cache.
- `def _build_text_layout(self, song_dict)` — Builds the title/artist/metadata marquee shared by all engines.
- `def _art_geometry(self)` — Returns the shared layout geometry for the artwork + text group.
- `def _apply_song_data(self, song_dict)` — Processes the song payload and pre-renders the UI elements.
- `def _render_live_frame(self)` — Handles the actual drawing of the active UI state to the screen.
- `def _build_art_surfaces(self, song_dict, raw_track, scaled_art, art_size)` — Build the engine's left-side graphic surfaces from the scaled art.
- `def _reset_art_surfaces(self)` — Null out whatever art surfaces this engine tracks (no art / failure).
- `def _draw_artwork(self, art_x, art_y, art_size)` — Draw the engine's left-side graphic for the current PLAYING frame.
- `def draw_frame(self)` — Renders the UI elements based on current state, applying the fade


## `python/display/display_utils.py`

- `def get_surface_signature(surface)` — Generates a fast, robust visual signature of a Pygame surface.
- `def download_image(url)` — Downloads an image from a URL and returns raw bytes.
- `def load_image_from_bytes(image_bytes)` — Converts raw bytes into a Pygame Surface.
- `def extract_dominant_color(surface)` — Averages the colors of an image to find the dominant color.
- `def blur_surface(surface, amt)` — A simple and fast box blur for Pygame surfaces.
- `def hex_to_rgb(hx)` — Converts hex color string to RGB tuple.
- `def avg_color(c1, c2)` — Computes the average of two RGB colors.
- `def parse_joecolor(joecolor_str)` — Parses Apple Music joecolor palette string.
- `def force_square_crop(surface)` — Forces a square crop of a Pygame surface.
- `def round_corners(surface, radius)` — Applies a smooth corner radius mask to a Pygame surface.
- `def generate_glow_base(width, height)` — Pre-renders a massive radial gradient for the full-screen pulsing background.
- `def create_spinning_vinyl_base(size, bg_color, color_primary, color_secondary)` — Creates the rotating colored pie-chart layer of the record.
- `def create_vinyl_overlay(size)` — Creates the static overlay (just grooves).
- `def create_circular_shadow(size)` — Creates a soft circular drop shadow for the spinning record.
- `def create_animated_gradient(width, height, theme_colors)` — Creates an oversized diagonal gradient surface so accent bands travel across the screen.
- `def create_art_glow(size, color_primary, color_secondary)` — Creates a bright theme-tinted halo that stays visible outside the album sleeve.
- `def cache_album_art(cache_key, surface, base_dir)` — Saves the current album art to a rolling cache directory for the collage screensaver.
- `def create_refresh_spinner(angle, radius, text, font, color)` — Generates a subtle rotating spinner surface using cached static ring/text and a reusable work buffer.

## `python/display/rust_ipc_client.py`

Phase 1 IPC display client that forwards state to the Rust GLES2 daemon.

Streams newline-delimited JSON (NDJSON) messages over `/tmp/nowplaying.sock`
following `rust/PROTOCOL.md`, allowing Python to keep handling audio capture,
YAMNet detection, and Shazam recognition while Rust renders at native 2K/60.

### class `RustIPCDisplay`
> Drop-in display backend that sends NDJSON frames to `now-playing-rs`.

- `def __init__(self, fullscreen, socket_path)`
- `def _connect_if_needed(self)`
- `def _send(self, payload)`
- `def set_status(self, message, fade)` — Sends an idle/startup status overlay message.
- `def set_clock(self)` — Transitions the Rust renderer to the mosaic clock screensaver.
- `def set_refreshing(self, active, retry_text)` — Toggles the top-right scanning spinner.
- `def _extract_theme(self, song_dict)`
- `def _cache_cover_art(self, song_dict)`
- `def update_song(self, song_dict)` — Sends a recognized track payload and cached artwork path to Rust.
- `def draw_frame(self)` — Streams smoothed microphone RMS level at ~30 Hz while playing.
- `def close(self)` — Closes the underlying Unix domain socket if open.


## `python/display/screensaver.py`

### class `ActiveAlbum`
> State machine for a single animating album cover on the collage.

- `def __init__(self, image_dict, x, y, max_size, lifespan, screen_w, screen_h)`
- `def update(self, dt)` — Updates internal scale, translates coordinates, and manages bounds during HOLDING.
- `def draw(self, surface)` — Calculates animations and renders the square.

### class `ClockScreensaver`

- `def __init__(self, width, height, scale_factor, font_regular, font_italic)`
- `def set_theme_colors(self, primary, secondary)` — Updates the subtle clock gradient colors from the last played track.
- `def _draw_from_bag(self, active_hashes)` — Draws the next album from a shuffled bag, avoiding on-screen and recently shown covers.
- `def refresh_cache(self)` — Incrementally syncs the history directory into the in-memory surface pool.
- `def _get_valid_position(self, size)` — Rejection sampling to find an overlapping-free coordinate on the screen.
- `def _try_spawn(self)` — Attempts to add a new image to the collage.
- `def _read_wifi_status()` — Reads wlan0 link state and signal strength (dBm) from sysfs/procfs.
- `def _get_wifi_icon_surface(self, connected, bars)` — Returns a cached, supersampled phone-style Wi-Fi icon surface.
- `def _draw_wifi_icon(self, surface, now)` — Polls Wi-Fi status periodically and renders the top-right status icon.
- `def _apply_vertical_gradient(self, text_surf, top_color, bottom_color)` — Applies a subtle vertical gradient to a white-rendered text surface.
- `def _draw_clock(self, surface, now)` — Renders the cached gradient date/time with a slow anti-burn-in jiggle.
- `def render(self, surface)` — Main tick function called by the display engine.


## `python/display/spinning_vinyl.py`

### class `SpinningVinylDisplay`
> Alternate engine: the album art becomes a large spinning picture-disc

- `def _build_art_surfaces(self, song_dict, raw_track, scaled_art, art_size)` — Turns the album art into a circular picture-disc record + shadow.
- `def _reset_art_surfaces(self)` — Clears the record surfaces when no art is available.
- `def _create_vinyl_record(self, surface, size)` — Creates a circular picture-disc vinyl from the album art.
- `def _draw_belt_drive(self, center_x, center_y, art_size)` — Draws a motor pulley at the upper-left with a drive belt wrapping the
- `def _draw_tone_arm(self, center_x, center_y, art_size)` — Draws a stylized metallic tone arm resting on the record.
- `def _draw_artwork(self, art_x, art_y, art_size)` — Draws the spinning picture-disc record with belt drive and tonearm.


## `python/display/text_scroller.py`

### class `SyncedScrollGroup`

- `def __init__(self, max_width, speed, pause_duration)` — Creates a synchronized scrolling marquee for multiple text surfaces.
- `def add_text(self, font, text, color, y_pos)` — Renders text and determines if it needs scrolling.
- `def build_cache(self)` — Pre-renders static text layouts into a single optimized surface if no scrolling is required.
- `def draw(self, screen, x)` — Advances the state machine framework and draws the elements.


## `python/main.py`

- `def load_display_engine(choice)` — Imports and returns the NowPlayingDisplay class for the chosen engine.
- `def parse_args()` — Parses command-line arguments.
### class `NowPlayingApp`

- `def __init__(self, display_choice)` — Initializes the main application, display, and audio engines.
- `def _update_status(self, msg, fade)` — Callback to safely push status updates to the display engine.
- `async def _process_song_match(self, song_dict)` — Handles state tracking and triggers a display update when a new song matches.
- `def _clear_track_state(self)` — Helper to cleanly wipe the track tracking variables and return to the screensaver.
- `def _handle_ml_miss(self)` — Handles logic for when ML detects no music, utilizing the 2-strike buffer.
- `async def _recognition_loop(self)` — Background task that continuously listens to the room using divided state checks.
- `def _handle_pygame_events(self)` — Processes keypresses and window close hooks from SDL.
- `async def run(self)` — Runs the main application thread loops cleanly.
- `def _shutdown(self)` — Safely cleans up background tasks and hardware interfaces.

- `async def main(display_choice)`
