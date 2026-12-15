#!/usr/bin/env bash
# English test: NASA "Houston We Have a Podcast" ep. 403 (public domain), 5 min from 0:36
# (the station promo before it is skipped). Serial runs, 4 threads, then WER scoring.
# Usage (Git Bash):  bash asr-bench/run_en.sh
set -u
cd "$(dirname "$0")"
SIM=common/stream_sim.py
run() {  # name venv adapter [ENV=VAL]
  local name=$1 venv=$2 adapter=$3; shift 3
  echo "=== $name  $(date +%T)"
  env ASR_LANG=en "$@" "$venv/.venv/Scripts/python.exe" $SIM --adapter "$adapter" \
      --segments data/segments_en.json --out "results/en-$name.json" --threads 4 \
      > "results/en-$name.log" 2>&1 || echo "!!! $name failed, see results/en-$name.log"
  taskkill //F //IM whisper-server.exe > /dev/null 2>&1 || true
}
run parakeet-v2        parakeet       parakeet-en/adapter.py   PARAKEET_EN_VERSION=v2
run parakeet-v3        parakeet       parakeet-en/adapter.py   PARAKEET_EN_VERSION=v3
run qwen3-asr          qwen3-asr      qwen3-asr/adapter.py
run whisper-turbo-f16  whisper-turbo  whisper-turbo/adapter.py WHISPER_TURBO_MODEL=ggml-large-v3-turbo.bin
echo "=== scoring $(date +%T)"
common/.venv/Scripts/python.exe common/score_en.py results/en-*.json
