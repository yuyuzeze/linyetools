#!/usr/bin/env bash
# Runs cargo in the rust/ workspace from any shell, via the MSYS2 UCRT64 toolchain.
#   scripts/cargo-ucrt.sh test -p kiku-storage
# KIKU_* and RUST_* variables are forwarded (Git Bash does not pass its environment to MSYS2 bash).
set -euo pipefail
msys="${MSYS2_ROOT:-$LOCALAPPDATA/msys64}"
repo="$(cd "$(dirname "$0")/.." && pwd)"
ws="$(cygpath -u "$repo/rust" 2>/dev/null || echo "$repo/rust")"
args=$(printf '%q ' "$@")
forward=""
while IFS='=' read -r name value; do
  [[ "$name" =~ ^(KIKU_|RUST_)[A-Za-z0-9_]*$ ]] && forward+="export $name=$(printf '%q' "$value"); "
done < <(env)
# whisper-rs-sys (kiku-asr) runs bindgen, which needs libclang.dll; UCRT64 ships it.
exec "$msys/usr/bin/bash" -lc "export MSYSTEM=UCRT64 PROCESSOR_ARCHITECTURE=\${PROCESSOR_ARCHITECTURE:-AMD64}; source /etc/profile; export LIBCLANG_PATH=\${LIBCLANG_PATH:-\$(cygpath -m /ucrt64/bin)}; $forward cd '$ws' && cargo $args"
