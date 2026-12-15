#!/usr/bin/env bash
# Multilang bench: English and Chinese candidates under the same live-caption simulation as the
# Japanese/English runs (Silero VAD segments, partial every 1 s, final per segment, 4 threads).
# Serial runs, then scoring.  Usage (Git Bash):  bash asr-bench/multilang/run.sh [base|hot|score]
set -u
cd "$(dirname "$0")/.."
PY=hotwords/.venv/Scripts/python.exe
SIM=common/stream_sim.py
EN=data/segments_en_2026-12-15.json
ZM=data/segments_zh_meeting.json
ZA=data/segments_zh_ascend.json

run() {  # out segments [ENV=VAL ...]
  local out=$1 segs=$2; shift 2
  echo "=== $out  $(date +%T)"
  env "$@" $PY $SIM --adapter multilang/adapter.py --segments "$segs" --out "results/ml-$out.json" --threads 4 \
      > "results/ml-$out.log" 2>&1 || echo "!!! $out failed, see results/ml-$out.log"
}

base() {
  run en-parakeet-v3        $EN ML_MODEL=parakeet-v3
  run en-parakeet-ultra     $EN ML_MODEL=parakeet-ultra
  run en-parakeet-110m-ctc  $EN ML_MODEL=parakeet-110m-ctc
  run en-sense-voice        $EN ML_MODEL=sense-voice ML_LANG=en
  run en-x-asr              $EN ML_MODEL=x-asr
  for clip in meeting ascend; do
    segs=data/segments_zh_$clip.json
    run zh-$clip-sense-voice        $segs ML_MODEL=sense-voice ML_LANG=zh
    run zh-$clip-sense-voice-auto   $segs ML_MODEL=sense-voice ML_LANG=auto
    run zh-$clip-paraformer         $segs ML_MODEL=paraformer-zh
    run zh-$clip-fire-red-asr2-ctc  $segs ML_MODEL=fire-red-asr2-ctc
    run zh-$clip-zipformer-ctc      $segs ML_MODEL=zipformer-ctc-zh
    run zh-$clip-x-asr              $segs ML_MODEL=x-asr
  done
}

hot() {
  for m in parakeet-v3 parakeet-ultra; do
    run en-$m-hw     $EN ML_MODEL=$m ML_HOTWORDS=multilang/hotwords_en.txt
    run en-$m-neg    $EN ML_MODEL=$m ML_HOTWORDS=multilang/hotwords_en_negative.txt
  done
  run en-parakeet-v3-hw-s2.5 $EN ML_MODEL=parakeet-v3 ML_HOTWORDS=multilang/hotwords_en.txt ML_HOTWORD_SCORE=2.5
  # What the app does: sherpa encodes the terms with the model's bpe.vocab.
  run en-parakeet-v3-hw-bpe  $EN ML_MODEL=parakeet-v3 ML_HOTWORDS=multilang/hotwords_en.txt ML_HOTWORDS_BPE=1
  run en-parakeet-v3-neg-bpe $EN ML_MODEL=parakeet-v3 ML_HOTWORDS=multilang/hotwords_en_negative.txt ML_HOTWORDS_BPE=1
  for clip in meeting ascend; do
    segs=data/segments_zh_$clip.json
    run zh-$clip-x-asr-hf-hw   $segs ML_MODEL=x-asr-hf ML_HOTWORDS=multilang/hotwords_zh_$clip.txt
    run zh-$clip-x-asr-hf-neg  $segs ML_MODEL=x-asr-hf ML_HOTWORDS=multilang/hotwords_zh_negative.txt
  done
}

score() {
  $PY common/score_en.py results/ml-en-*.json
  $PY multilang/score_zh.py results/ml-zh-*.json
  $PY multilang/hotword_recall.py multilang/hotwords_en.txt results/ml-en-*.json
  for clip in meeting ascend; do
    [ -f multilang/hotwords_zh_$clip.txt ] && $PY multilang/hotword_recall.py multilang/hotwords_zh_$clip.txt results/ml-zh-$clip-*.json
  done
}

extra() {
  run en-sense-voice-2024 $EN ML_MODEL=sense-voice-2024 ML_LANG=en
  run en-x-asr-hf         $EN ML_MODEL=x-asr-hf
  for clip in meeting ascend; do
    segs=data/segments_zh_$clip.json
    run zh-$clip-sense-voice-2024       $segs ML_MODEL=sense-voice-2024 ML_LANG=zh
    run zh-$clip-sense-voice-2024-auto  $segs ML_MODEL=sense-voice-2024 ML_LANG=auto
    run zh-$clip-x-asr-hf               $segs ML_MODEL=x-asr-hf
  done
}

case "${1:-base}" in
  base) base; extra; score ;;
  extra) extra; score ;;
  hot) hot; score ;;
  score) score ;;
esac
