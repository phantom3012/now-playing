#!/bin/bash
set -euo pipefail

cd /home/tadinada/now-playing/rust
exec ./target/release/now-playing-rs --standalone "$@"
