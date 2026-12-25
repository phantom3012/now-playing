#!/bin/bash
set -euo pipefail

cd /home/tadinada/now-playing
source .venv/bin/activate
exec python python/main.py "$@"
