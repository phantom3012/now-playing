# CLI Options, Configuration & Operations

This guide covers runtime flags, environment variables, `systemd` deployment, tuning, debugging, and switching between the Rust (`v2.0.0-rust`), hybrid IPC, and legacy Python (`v1.0.0-python`) modes.

---

## Rust Binary (`now-playing-rs`) CLI Options

Run `./target/release/now-playing-rs --help` from `rust/` to see the live help text:

| Flag | Values | Default | Environment Variable | Description |
|------|--------|---------|----------------------|-------------|
| `--standalone` | flag | off (`ipc`) | — | Run 100% native Rust audio, `YAMNet` TFLite, and Shazam (no Python). |
| `--display` | `standard` \| `vinyl` | `standard` | — | `standard`: album sleeve + shadow + glow. `vinyl`: adds spinning vinyl disc behind sleeve. |
| `--brightness` | `0.1..=1.0` | `0.50` | `NOWPLAYING_BRIGHTNESS` | Zero-overhead software dimmer blended into the final pass. |
| `--mic-gain` | `0.1..=6.0` | `1.80` | `NOWPLAYING_MIC_GAIN` | Software PCM gain boost applied to the `48 kHz` capture stream. |
| `--yamnet-threshold` | `0.05..=0.95` | `0.30` | `NOWPLAYING_YAMNET_THRESHOLD` | Minimum `YAMNet` music confidence required to trigger Shazam. |
| `-h`, `--help` | flag | — | — | Print usage and exit. |

### Examples

```bash
# Default standalone service (50% brightness, sleeve layout, 1.8x gain, 0.30 gate)
./run_rust.sh

# Pass flags straight through run_rust.sh
./run_rust.sh --display vinyl --brightness 0.75 --yamnet-threshold 0.40

# Tune via environment variables (useful in systemd unit files)
NOWPLAYING_BRIGHTNESS=0.65 NOWPLAYING_MIC_GAIN=1.40 ./run_rust.sh
```

---

## Tuning Mic Gain vs. YAMNet Independently

These two controls are completely separate:

1. **Mic gain (`--mic-gain` / `NOWPLAYING_MIC_GAIN` or `alsamixer -c 1`):**
   - Scales raw waveform amplitude before `YAMNet`, Shazam, and the audio-reactive glow.
   - Prefer adjusting hardware ALSA capture gain first so you don't amplify mic self-noise.
   - Lower it if glow pegs at max or audio clips; raise slightly for quiet rooms.
2. **YAMNet threshold (`--yamnet-threshold` / `NOWPLAYING_YAMNET_THRESHOLD`):**
   - Controls *classifier confidence* (`0.0–1.0`) needed to start a Shazam scan.
   - Raise to `0.40–0.50` if faint background sound triggers false scans.
   - Lower to `0.25` if quiet real music is missed.

---

## Screenshots (`SIGUSR1`)

`now-playing-rs` supports zero-bloat native backbuffer captures without external screenshot tools:

```bash
kill -USR1 $(pgrep -x now-playing-rs)
# Writes /tmp/frame.png (2048x1152 RGBA, <2s in release builds)
```

---

## Runtime Files (All Gitignored)

| Path | Purpose |
|------|---------|
| `now_playing.json` | Latest Shazam match or error state (`is_recognized`, metadata, or `error`). |
| `recent_themes.json` | Up to 20 recently matched album-art palettes for ambient status & clock gradients. |
| `album_cache/` | Deduplicated cached album art (exact byte hash + 8x8 `aHash`, capped at 50 files). |
| `debug_mic.wav` | Written only in Python when `self.debug_mic = True`. |

---

## Launchers & Switching Modes

| Script | Mode | Use Case |
|--------|------|----------|
| `./run_rust.sh` | **100% Rust (`--standalone`)** | Default `nowplaying.service` boot target (`~59 FPS` @ `2048×1152`). |
| `./run_hybrid.sh` | Hybrid IPC | Python audio/ML/`shazamio_core` -> Rust GLES2 display over `/tmp/nowplaying.sock`. |
| `./run.sh` | Legacy Python (`v1.0.0-python`) | Pure Pygame/Python fallback (`--display standard` / `--display vinyl`). |

### `systemd` Service

`/etc/systemd/system/nowplaying.service`:

```ini
[Unit]
Description=Now Playing Display (100% Rust GLES2)
After=network.target sound.target

[Service]
Type=simple
User=tadinada
WorkingDirectory=/home/tadinada/now-playing
ExecStart=/home/tadinada/now-playing/run_rust.sh
Restart=always
RestartSec=5
Environment="SDL_VIDEODRIVER=kmsdrm"
Environment="LC_ALL=C.UTF-8"
Environment="LANG=C.UTF-8"
StandardOutput=journal
StandardError=journal

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now nowplaying.service
journalctl -u nowplaying -f
```
