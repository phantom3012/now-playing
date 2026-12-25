# Python vs. Rust Comparison

Both implementations live cleanly in this repository (`v1.0.0-python` tag preserved intact; `main` runs `v2.0.0-rust` / standalone Rust by default).

---

## Side-by-Side Metrics (Raspberry Pi 3B, `aarch64`)

Measured on live hardware (`BCM2837` Cortex-A53, `905 MB` RAM, native **`2048×1152@60`** monitor via `kmsdrm`):

| Metric | Python (`v1.0.0-python`) | Rust (`main` / `v2.0.0-rust`) |
|--------|--------------------------|-------------------------------|
| **Rendering stack** | Pygame (CPU/software SDL blits) | OpenGL ES 2.0 (`glow` + `sdl2` `kmsdrm`) |
| **Native 2K (`2048×1152`) FPS** | Software SDL blits | **`58.4–59.8 FPS`** (steady VSync) |
| **Live CPU usage (out of 400%)** | **`66.4%`** (`python/main.py`) | **`~17–23%`** total across 4 cores (**~3× lower**) |
| **Memory (RSS)** | **`201 MB`** (`205,608 KB`) | **`~148–164 MB`** (**~25% less**, `>600 MB` free) |
| **Binary / Runtime** | Python 3.11 + `.venv` | **`4.2 MB`** stripped binary (zero Python) |
| **Startup to render loop** | **`7.5s`** (`main.py` measured) | **`~0.25s`** (**~30× faster**) |
| **Audio capture** | `arecord` `48 kHz` mono `S16_LE` | `arecord` `48 kHz` mono `S16_LE` (`12s` ring) |
| **ML gate** | `tflite_runtime` `YAMNet` (`num_threads=2`) | Direct `libtensorflowlite_c.so` FFI (`num_threads=2`) |
| **Shazam fingerprinting** | `shazamio` + `shazamio_core` | Pure-Rust SongRec/`shazamio_core` TLV (`rustfft` + `crc32fast`) |
| **Display layouts** | `--display standard` \| `vinyl` | `--display standard` \| `vinyl` |
| **Brightness control** | None | `--brightness` (`0.1–1.0`, default `0.50`) |
| **Runtime tuning flags** | Edit source files | `--mic-gain`, `--yamnet-threshold`, `--brightness`, `--help` |
| **Album art dedup** | 8×8 visual hash | Exact byte hash + 8×8 `aHash` (`Hamming <= 4`) + 50-file cap |
| **Mosaic hot-reload** | Startup scan | Live `add_if_unique()` on every new cover |
| **Screenshot hook** | None | Built-in `SIGUSR1` -> `/tmp/frame.png` |
| **Theme history** | Static idle colors | Persisted `recent_themes.json` (last 20 album palettes) |

---

## Live Thread & Core Distribution (Rust Standalone)

Measured with `ps -L -p $(pgrep -x now-playing-rs) -o pid,tid,psr,%cpu,comm` on Pi 3B:

```text
  PID     TID PSR %CPU COMMAND
24420   24420   3 13.1 now-playing-rs   # GLES2 2048x1152@60 render loop
24420   24423   0  0.2 audio-capture    # 48 kHz ALSA ring buffer reader
24420   24424   1  0.1 rms-stream       # 30 Hz audio-reactive RMS channel
24420   24425   3  4.7 recognition-loo  # YAMNet + Shazam state machine
24420   24428   1  0.0 recognition-loo  # TFLite worker thread 1
24420   24429   1  4.8 recognition-loo  # TFLite worker thread 2
```

TFLite is explicitly capped to **`num_threads = 2`** so ML never crowds out the render or audio threads, and the Linux scheduler spreads all threads across the 4 Cortex-A53 cores without hard affinity locks.

---

## Architecture Mirroring

| Responsibility | Python | Rust (`rust/src/`) |
|----------------|--------|--------------------|
| Entrypoint & CLI | `python/main.py` | `main.rs` |
| Recognition state machine | `python/main.py` (`NowPlayingApp`) | `app.rs` |
| Audio capture & resampler | `python/audio/audio_engine.py` | `audio/engine.rs` |
| Local `YAMNet` detector | `python/audio/music_detector.py` | `audio/ml.rs` |
| Shazam TLV & metadata | `python/audio/audio_utils.py` + `shazamio` | `audio/shazam.rs` |
| Display loop & fades | `python/display/display_base.py` | `display/renderer.rs` |
| Textures, swatch, `aHash` | `python/display/display_utils.py` | `display/assets.rs` |
| Text rasterizer & marquee | `python/display/text_scroller.py` | `display/text.rs` |
| Clock & drifting mosaic | `python/display/screensaver.py` | `display/mosaic.rs` |
| Wi-Fi bars | — | `common/wifi.rs` |
| Config & layout enum | `python/common/paths.py` | `common/config.rs` |
| Hybrid IPC bridge | `python/display/rust_ipc_client.py` | `common/ipc.rs` + `common/protocol.rs` |

---

## Key Hardware Lessons Solved in Rust

- **Cortex-A53 without ARMv8 crypto:** Pi 3B (`BCM2837`) lacks `aes`/`sha2` instructions; `rust/.cargo/config.toml` sets `-C target-cpu=cortex-a53 -C target-feature=-aes,-sha2` to prevent `SIGILL`.
- **VideoCore IV `GL_MAX_TEXTURE_SIZE = 2048`:** `display/text.rs` auto-fits textures to `<= 1960px` so long strings never turn into black bars.
- **VideoCore IV marquee guard-band glitch:** `display/renderer.rs` horizontally clips marquee quads in vertex/UV space (`u_u_range`) so no vertex ever exceeds `[left_x, right_limit_x]`.
- **JPEG covers with `.png` extensions:** `display/assets.rs` decodes using `with_guessed_format()` with both `png` and `jpeg` enabled.

---

## Git Milestones

- **`v1.0.0-python`** — Untouched pure Python/Pygame baseline.
- **`v2.0.0-rust`** — First 100% standalone Rust cutover (`run_rust.sh`, live Shazam Try 0 match).
- **`main`** — Final `audio/` + `display/` + `common/` Rust layout, opaque mosaic + `aHash` hot-reload, persisted `recent_themes.json`, runtime CLI tuning flags, and generated API docs.
