#!/usr/bin/env bash
# Downloads the multilang bench inputs into git-ignored folders:
#   models/<name>/   sherpa-onnx model archives (k2-fsa "asr-models" release), extracted
#   dl/              source audio (NASA ep. 403 mp3, one AISHELL-4 test meeting, ASCEND test parquet)
# Usage (Git Bash, from anywhere):  bash asr-bench/multilang/fetch.sh [models|audio]
set -eu
cd "$(dirname "$0")"
mkdir -p models dl
REL=https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models

MODELS=(
  # English
  sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8
  sherpa-onnx-nemo-parakeet-tdt-0.6b-ultra-int8
  sherpa-onnx-nemo-parakeet_tdt_ctc_110m-en-36000-int8
  # Chinese
  sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2025-09-09
  sherpa-onnx-paraformer-zh-int8-2025-10-07
  sherpa-onnx-fire-red-asr2-ctc-zh_en-int8-2026-02-25
  sherpa-onnx-zipformer-ctc-zh-int8-2025-07-03
  sherpa-onnx-x-asr-zipformer-transducer-zh-en-punct-int8-2026-06-03
)

fetch_models() {
  for m in "${MODELS[@]}"; do
    if [ -d "models/$m" ]; then echo "have $m"; continue; fi
    echo "=== $m"
    curl -fL --retry 3 -o "models/$m.tar.bz2" "$REL/$m.tar.bz2"
    tar -xjf "models/$m.tar.bz2" -C models
    rm "models/$m.tar.bz2"
  done
}

fetch_audio() {
  # NASA "Houston We Have a Podcast" ep. 403 (public domain)
  [ -f dl/ep403.mp3 ] || curl -fL --retry 3 -o dl/ep403.mp3 \
    https://www.nasa.gov/wp-content/uploads/2025/11/ep403-positive-impacts.mp3
  # AISHELL-4 test meeting S_R004S03C01 (Apache-2.0, 8-channel far-field array)
  local A4=https://huggingface.co/datasets/AISHELL/AISHELL-4/resolve/main/test
  [ -f dl/S_R004S03C01.flac ] || curl -fL --retry 3 -o dl/S_R004S03C01.flac "$A4/wav/S_R004S03C01.flac"
  [ -f dl/S_R004S03C01.TextGrid ] || curl -fL --retry 3 -o dl/S_R004S03C01.TextGrid "$A4/TextGrid/S_R004S03C01.TextGrid"
  # ASCEND test split (CC BY-SA 4.0), Hong Kong Mandarin/English conversations
  [ -f dl/ascend_test.parquet ] || curl -fL --retry 3 -o dl/ascend_test.parquet \
    "https://huggingface.co/datasets/CAiRE/ASCEND/resolve/refs%2Fconvert%2Fparquet/main/test/0000.parquet"
}

case "${1:-all}" in
  models) fetch_models ;;
  audio) fetch_audio ;;
  *) fetch_audio; fetch_models ;;
esac
echo "done"
