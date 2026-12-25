#!/bin/bash
set -euo pipefail

cd /home/tadinada/now-playing

# Start Rust GLES2 display daemon (cwd=rust/ so repo_root resolves correctly)
(cd /home/tadinada/now-playing/rust && exec ./target/release/now-playing-rs) &
RUST_PID=$!

cleanup() {
    kill -TERM "$RUST_PID" 2>/dev/null || true
    wait "$RUST_PID" 2>/dev/null || true
}
trap cleanup EXIT INT TERM

# Wait briefly for /tmp/nowplaying.sock to be ready
for _ in $(seq 1 30); do
    [ -S /tmp/nowplaying.sock ] && break
    sleep 0.1
done

source .venv/bin/activate
python python/main.py --display rust
