#!/usr/bin/env bash
# Fails if graphics API code appears outside knead-render.
set -euo pipefail
cd "$(dirname "$0")/.."
if grep -rnE '\b[Gg]les|backend::egl|\bffi::egl|\bash::' crates --include='*.rs' --exclude-dir=knead-render; then
    echo "Move this into crates/knead-render." >&2
    exit 1
fi
