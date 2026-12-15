#!/usr/bin/env bash
# Official timings: run every model/variant one after another (never in parallel),
# 4 threads each, then score all results against data/reference_5min.txt.
# Usage (Git Bash, from anywhere):  bash asr-bench/run_all.sh
set -u
cd "$(dirname "$0")"
SIM=common/stream_sim.py
run() {  # name venv adapter [ENV=VAL]
  local name=$1 venv=$2 adapter=$3; shift 3
  echo "=== $name  $(date +%T)"
  env "$@" "$venv/.venv/Scripts/python.exe" $SIM --adapter "$adapter" \
      --out "results/$name.json" --threads 4 > "results/$name.log" 2>&1 \
    && tail -n 3 "results/$name.log" | head -n 1 || echo "!!! $name failed, see results/$name.log"
  taskkill //F //IM whisper-server.exe > /dev/null 2>&1 || true
}
run reazonspeech-k2        reazonspeech-k2 reazonspeech-k2/adapter.py
run reazonspeech-k2-fp32   reazonspeech-k2 reazonspeech-k2/adapter_fp32.py
run parakeet               parakeet        parakeet/adapter.py
run parakeet-ctc           parakeet        parakeet/adapter.py      PARAKEET_VARIANT=ctc-int8
run kotoba-whisper         kotoba-whisper  kotoba-whisper/adapter.py
run kotoba-whisper-f16     kotoba-whisper  kotoba-whisper/adapter.py KOTOBA_GGML=ggml-kotoba-whisper-v2.0.bin
run whisper-turbo          whisper-turbo   whisper-turbo/adapter.py
run whisper-turbo-f16      whisper-turbo   whisper-turbo/adapter.py  WHISPER_TURBO_MODEL=ggml-large-v3-turbo.bin
run qwen3-asr              qwen3-asr       qwen3-asr/adapter.py
echo "=== scoring $(date +%T)"
common/.venv/Scripts/python.exe common/score.py results/*.json
