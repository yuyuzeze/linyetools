#!/usr/bin/env bash
# Runs cargo in the rust/ workspace from any shell, via the MSYS2 UCRT64 toolchain.
#   scripts/cargo-ucrt.sh test -p kiku-storage
set -euo pipefail
msys="${MSYS2_ROOT:-$LOCALAPPDATA/msys64}"
repo="$(cd "$(dirname "$0")/.." && pwd)"
ws="$(cygpath -u "$repo/rust" 2>/dev/null || echo "$repo/rust")"
args=$(printf '%q ' "$@")
exec "$msys/usr/bin/bash" -lc "export MSYSTEM=UCRT64 PROCESSOR_ARCHITECTURE=\${PROCESSOR_ARCHITECTURE:-AMD64}; source /etc/profile; cd '$ws' && cargo $args"
