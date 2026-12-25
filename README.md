# Now Playing — Ambient Music Display for Raspberry Pi

![Release](https://img.shields.io/badge/release-v2.0.0--rust-blue?style=flat-square)
![Standalone](https://img.shields.io/badge/standalone-4.2%20MB%20(No%20Python)-0ea5e9?style=flat-square)
![Rust](https://img.shields.io/badge/rust-1.100%2B-orange?style=flat-square&logo=rust&logoColor=white)
![License](https://img.shields.io/badge/license-MIT-green?style=flat-square)

![Platform](https://img.shields.io/badge/platform-Raspberry%20Pi%203B%20%7C%20Linux%20aarch64-c51a4a?style=flat-square&logo=raspberrypi&logoColor=white)
![GLES2](https://img.shields.io/badge/OpenGL%20ES-2.0%20%C2%B7%202048%C3%971152%4060-5586A4?style=flat-square&logo=opengl&logoColor=white)
![TFLite](https://img.shields.io/badge/TFLite-YAMNet%20(2%20threads)-FF6F00?style=flat-square&logo=tensorflow&logoColor=white)
![Python Legacy](https://img.shields.io/badge/legacy-Python%203.11%20(v1.0.0--python)-3776AB?style=flat-square&logo=python&logoColor=white)

An always-on Raspberry Pi music display that listens to the room, screens audio locally with **YAMNet**, identifies playing tracks via a reverse-engineered Shazam API, and renders crisp album art at native **`2048×1152@60`** directly over `kmsdrm` (no desktop environment required). When the room is quiet, it transitions smoothly into a clock screensaver surrounded by a drifting collage of opaque album covers.

This repository ships **two complete versions**:
- **Rust (`main`, default on boot)** — `4.2 MB` standalone binary, OpenGL ES 2.0, **`~59 FPS`** at `2048×1152`, **`~17–23%` CPU** (vs. `66.4%` in Python), zero Python at runtime.
- **Python (`v1.0.0-python` tag / `./run.sh`)** — original Pygame + `shazamio` implementation, preserved intact.

---

## Screenshots — Rust vs. Python

Side-by-side comparison across the full recognition lifecycle. Status screens (*Listening*, *Not recognized*, *Now Playing*) cycle randomly through the persisted 20-album palette history (`recent_themes.json`).

| Screen | Rust (`main` / `v2.0.0-rust`) | Python (`v1.0.0-python`) |
|--------|-------------------------------|--------------------------|
| **Clock screensaver** | ![Rust clock](demo-images/rust-05-clock.png) | ![Python clock](demo-images/05a-clock-screensaver.png) |
| **Listening to room** | ![Rust listening](demo-images/rust-01-listening.png) | ![Python listening](demo-images/01-listening.png) |
| **Not recognized / retrying** | ![Rust not recognized](demo-images/rust-02-not-recognized.png) | ![Python not recognized](demo-images/02a-not-recognized.png) |
| **Now Playing** | ![Rust now playing](demo-images/rust-03-now-playing.png) | ![Python now playing](demo-images/02-now-playing.png) |
| **Active song (sleeve)** | ![Rust song](demo-images/rust-04-song-standard.png) | ![Python song](demo-images/03-album-sleeve.png) |
| **Spinning vinyl (`--display vinyl`)** | ![Rust vinyl](demo-images/rust-04b-song-vinyl.png) | ![Python vinyl](demo-images/04-spinning-vinyl.png) |

---

## Quick Comparison

| | Rust (`main`, **default**) | Python (`v1.0.0-python`) |
|---|---|---|
| **Display** | OpenGL ES 2.0 (`kmsdrm`) | Pygame (software blits) |
| **Startup to first frame** | **`~0.25s`** | **`7.5s`** |
| **CPU / RAM** | **`~17–23%`** CPU · **`~148–164 MB`** RSS | **`66.4%`** CPU · **`201 MB`** RSS |
| **Native 2K FPS** | **`58.4–59.8 FPS`** (GLES2 VSync) | Software SDL blits |
| **ML / Shazam** | Native `libtensorflowlite_c.so` + pure-Rust TLV | `tflite_runtime` + `shazamio_core` |
| **Launch command** | `./run_rust.sh` | `./run.sh` |
| **Runtime tuning** | `--display`, `--brightness`, `--mic-gain`, `--yamnet-threshold` | Edit source files |

See the full benchmark & architecture breakdown in **[`docs/python-vs-rust.md`](docs/python-vs-rust.md)**.

---

## Quick Setup

### Option A — Rust Standalone (Recommended / Default)

```bash
# 1. System libraries (Pi OS / Debian)
sudo apt update && sudo apt install -y libsdl2-dev alsa-utils git curl build-essential
# Ensure libtensorflowlite_c.so is installed in /usr/local/lib/ and run `sudo ldconfig`

# 2. Build optimized release binary
cd ~/now-playing/rust
cargo build --release --features kmsdrm,tflite -j2

# 3. Run standalone (zero Python)
cd ~/now-playing
./run_rust.sh
# Optional flags: ./run_rust.sh --display vinyl --brightness 0.70 --yamnet-threshold 0.35
```

### Option B — Legacy Python (`v1.0.0-python`)

```bash
sudo apt update && sudo apt install -y python3-venv python3-pygame alsa-utils
cd ~/now-playing
python3 -m venv .venv && source .venv/bin/activate
pip install -r python/requirements.txt
./run.sh                    # standard sleeve layout
python python/main.py --display vinyl
```

### Run on Boot (`systemd`)

```bash
sudo systemctl enable --now nowplaying.service
systemctl status nowplaying
journalctl -u nowplaying -f
```

Full `systemd` unit file, hybrid IPC mode (`./run_hybrid.sh`), and troubleshooting live in **[`docs/cli-and-config.md`](docs/cli-and-config.md)**.

---

## Documentation

| Doc | Contents |
|-----|----------|
| **[`docs/cli-and-config.md`](docs/cli-and-config.md)** | Complete CLI options, env vars, `systemd`, `SIGUSR1` screenshots, mic/YAMNet tuning, switching modes |
| **[`docs/python-vs-rust.md`](docs/python-vs-rust.md)** | Full CPU/RAM/FPS comparison, live per-thread core placement, architecture map, hardware notes |
| **[`docs/api/rust/`](docs/api/rust/now_playing_rs/index.html)** | Generated Rustdoc HTML (`cargo doc --no-deps --features kmsdrm,tflite`) |
| **[`docs/api/python.md`](docs/api/python.md)** | Generated Python API reference from docstrings |
| **[`rust/PROTOCOL.md`](rust/PROTOCOL.md)** | Phase 1 NDJSON Unix-socket IPC protocol (used by `./run_hybrid.sh`) |

---

## Credits

- [**SongRec**](https://github.com/marin-m/SongRec) & [**ShazamIO**](https://github.com/shazamio/ShazamIO) — reverse-engineered Shazam fingerprinting & API research (this project uses **no** official Shazam SDK or API).
- **YAMNet** — Google's TensorFlow Lite audio event classifier used locally to gate recognition on music.
- **SDL2 + OpenGL ES 2.0 (`glow`)** — direct framebuffer rendering via `kmsdrm`.

Released under the [MIT License](LICENSE).
