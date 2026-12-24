# Now Playing — Phase 1 IPC Protocol (`v1`)

During Phase 1 (hybrid mode), the existing Python backend handles audio capture,
YAMNet music detection, and Shazam recognition, and sends newline-delimited JSON
(NDJSON) messages over a local Unix domain socket to the Rust GLES2 display
binary.

- **Socket path:** `/tmp/nowplaying.sock`
- **Transport:** Unix stream socket, UTF-8, one JSON object per line (`\n`)
- **Direction:** Python (client) → Rust display (server)
- **Resilience:** If Python disconnects or restarts, the Rust display continues
  rendering the clock screensaver / last state and accepts new connections.

## Message Types

Every message has a `"type"` field:

### 1. `status`
Updates the idle/startup/status overlay.
```json
{
  "type": "status",
  "message": "Listening for music...",
  "fade": true
}
```

### 2. `clock`
Transitions the display to the mosaic album-cover clock screensaver.
```json
{
  "type": "clock"
}
```

### 3. `track`
Displays a recognized track with theme colors extracted from Shazam `joecolor`.
```json
{
  "type": "track",
  "title": "Midnight City",
  "artist": "M83",
  "album": "Hurry Up, We're Dreaming",
  "release_year": "2011",
  "cover_art_path": "/home/tadinada/now-playing/album_cache/M83HurryUpWereDreaming.png",
  "theme": {
    "bg": [24, 36, 54],
    "primary": [106, 168, 255],
    "secondary": [195, 125, 235],
    "tertiary": [43, 67, 104],
    "quaternary": [226, 232, 245]
  }
}
```

### 4. `rms`
Updates the normalized live microphone level (`0.0` to `1.0`) for the
audio-reactive glow behind the artwork. Sent at ~30–60 Hz while `PLAYING`.
```json
{
  "type": "rms",
  "level": 0.42
}
```

### 5. `refreshing`
Toggles the top-right scanning spinner while a track is already displayed.
```json
{
  "type": "refreshing",
  "active": true,
  "retry_text": "1"
}
```
