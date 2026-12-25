"""Phase 1 IPC display client that forwards state to the Rust GLES2 daemon.

Streams newline-delimited JSON (NDJSON) messages over `/tmp/nowplaying.sock`
following `rust/PROTOCOL.md`, allowing Python to keep handling audio capture,
YAMNet detection, and Shazam recognition while Rust renders at native 2K/60.
"""

import hashlib
import json
import os
import socket
import time

import common.logger_utils as logger_utils
import display.display_utils as display_utils

logger = logger_utils.get_logger("RustIPC")

DEFAULT_SOCKET_PATH = "/tmp/nowplaying.sock"
CACHE_DIR = os.path.join(
    os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
    "album_cache",
)


class RustIPCDisplay:
    """Drop-in display backend that sends NDJSON frames to `now-playing-rs`."""

    def __init__(self, fullscreen=True, socket_path=DEFAULT_SOCKET_PATH):
        del fullscreen
        self.socket_path = socket_path
        self.display_state = "CLOCK"
        self.audio_rms_getter = None
        self._sock = None
        self._last_rms_sent = 0.0
        self._last_connect_attempt = 0.0

    def _connect_if_needed(self):
        if self._sock is not None:
            return True
        now = time.monotonic()
        if now - self._last_connect_attempt < 1.0:
            return False
        self._last_connect_attempt = now
        try:
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sock.settimeout(0.5)
            sock.connect(self.socket_path)
            self._sock = sock
            logger.info(f"Connected to Rust display socket: {self.socket_path}")
            return True
        except OSError:
            return False

    def _send(self, payload):
        if not self._connect_if_needed():
            return
        try:
            data = (json.dumps(payload) + "\n").encode("utf-8")
            self._sock.sendall(data)
        except OSError:
            logger.warning("Lost connection to Rust display socket; will reconnect.")
            self.close()

    def set_status(self, message, fade=True):
        """Sends an idle/startup status overlay message."""
        self.display_state = "STATUS"
        self._send({"type": "status", "message": message, "fade": bool(fade)})

    def set_clock(self):
        """Transitions the Rust renderer to the mosaic clock screensaver."""
        self.display_state = "CLOCK"
        self._send({"type": "clock"})

    def set_refreshing(self, active, retry_text=""):
        """Toggles the top-right scanning spinner."""
        self._send(
            {
                "type": "refreshing",
                "active": bool(active),
                "retry_text": str(retry_text),
            }
        )

    def _extract_theme(self, song_dict):
        raw_track = song_dict.get("raw_data", {}).get("track", {})
        joe = raw_track.get("images", {}).get("joecolor", "") or song_dict.get("joecolor") or ""
        try:
            palette = display_utils.parse_joecolor(joe)
            if palette:
                theme = {
                    "bg": list(palette.get("b", (40, 40, 40))),
                    "primary": list(palette.get("p", (255, 255, 255))),
                    "secondary": list(palette.get("s", (220, 220, 220))),
                    "tertiary": list(palette.get("t", (180, 180, 180))),
                    "quaternary": list(palette.get("q", (150, 150, 150))),
                }
                logger.info(f"Parsed joecolor theme: {theme}")
                return theme
        except Exception as exc:
            logger.warning(f"Failed to parse joecolor '{joe}': {exc}")
        return {
            "bg": [40, 40, 40],
            "primary": [106, 168, 255],
            "secondary": [195, 125, 235],
            "tertiary": [60, 75, 110],
            "quaternary": [226, 232, 245],
        }

    def _cache_cover_art(self, song_dict):
        image_bytes = song_dict.get("image_bytes")
        if not image_bytes:
            return None
        os.makedirs(CACHE_DIR, exist_ok=True)
        digest = hashlib.sha256(image_bytes).hexdigest()
        # Reuse existing file if identical cover art is already cached.
        for name in os.listdir(CACHE_DIR):
            if not name.lower().endswith(".png"):
                continue
            existing = os.path.join(CACHE_DIR, name)
            try:
                with open(existing, "rb") as handle:
                    if hashlib.sha256(handle.read()).hexdigest() == digest:
                        return existing
            except OSError:
                continue

        key = "".join(
            ch
            for ch in (
                (song_dict.get("artist") or "") + (song_dict.get("album") or "")
            )
            if ch.isalnum()
        )
        if not key:
            key = str(song_dict.get("track_key") or digest[:12])
        path = os.path.join(CACHE_DIR, f"{key}.png")
        try:
            with open(path, "wb") as handle:
                handle.write(image_bytes)
            return path
        except OSError:
            return None

    def update_song(self, song_dict):
        """Sends a recognized track payload and cached artwork path to Rust."""
        self.display_state = "PLAYING"
        cover_path = self._cache_cover_art(song_dict)
        logger.info(f"Sending track to Rust display: '{song_dict.get('title')}' cover={cover_path}")
        self._send(
            {
                "type": "track",
                "title": song_dict.get("title") or "Unknown Title",
                "artist": song_dict.get("artist") or "Unknown Artist",
                "album": song_dict.get("album") or "",
                "release_year": str(song_dict.get("release_year") or ""),
                "cover_art_path": cover_path,
                "theme": self._extract_theme(song_dict),
            }
        )

    def draw_frame(self):
        """Streams smoothed microphone RMS level at ~30 Hz while playing."""
        if self.display_state != "PLAYING" or self.audio_rms_getter is None:
            return
        now = time.monotonic()
        if now - self._last_rms_sent < (1.0 / 30.0):
            return
        self._last_rms_sent = now
        try:
            # audio_engine.current_rms is already normalized to 0.0..=1.0.
            level = min(1.0, max(0.0, float(self.audio_rms_getter())))
            self._send({"type": "rms", "level": round(level, 4)})
        except Exception:
            pass

    def close(self):
        """Closes the underlying Unix domain socket if open."""
        if self._sock is not None:
            try:
                self._sock.close()
            except OSError:
                pass
            self._sock = None
