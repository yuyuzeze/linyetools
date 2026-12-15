"""Run Silero VAD over the test audio once, in a streaming way (100 ms chunks),
and save the speech segments so every model sees exactly the same segments.

For each segment we record:
  start / end      speech start/end in audio seconds
  ready            audio time at which a live VAD would have closed the segment
                   (end + trailing silence, or the forced cut at max length)

Usage: common/.venv/Scripts/python.exe common/make_segments.py
"""
import json
import sys
import pathlib
import wave

import numpy as np
import sherpa_onnx

ROOT = pathlib.Path(__file__).resolve().parents[1]
WAV = ROOT / (sys.argv[1] if len(sys.argv) > 1 else "data/136_5min.wav")
OUT = ROOT / (sys.argv[2] if len(sys.argv) > 2 else "data/segments.json")
SR = 16000

MIN_SILENCE = 0.5   # s of silence that closes a segment
MIN_SPEECH = 0.25
MAX_SPEECH = 15.0   # forced cut, keeps every segment < 30 s for whisper-style models
THRESHOLD = 0.5


def load_wav(path):
    with wave.open(str(path), "rb") as w:
        assert w.getframerate() == SR and w.getnchannels() == 1 and w.getsampwidth() == 2
        data = w.readframes(w.getnframes())
    return np.frombuffer(data, dtype=np.int16).astype(np.float32) / 32768.0


def main():
    audio = load_wav(WAV)
    cfg = sherpa_onnx.VadModelConfig()
    cfg.silero_vad.model = str(ROOT / "common" / "silero_vad.onnx")
    cfg.silero_vad.threshold = THRESHOLD
    cfg.silero_vad.min_silence_duration = MIN_SILENCE
    cfg.silero_vad.min_speech_duration = MIN_SPEECH
    cfg.silero_vad.max_speech_duration = MAX_SPEECH
    cfg.sample_rate = SR
    vad = sherpa_onnx.VoiceActivityDetector(cfg, buffer_size_in_seconds=120)

    segs = []
    chunk = SR // 10  # 100 ms, like a live microphone callback
    fed = 0
    for i in range(0, len(audio), chunk):
        piece = audio[i:i + chunk]
        vad.accept_waveform(piece)
        fed += len(piece)
        while not vad.empty():
            s = vad.front
            start = s.start / SR
            end = start + len(s.samples) / SR
            segs.append({"start": round(start, 3), "end": round(end, 3),
                         "ready": round(fed / SR, 3)})
            vad.pop()
    vad.flush()
    while not vad.empty():
        s = vad.front
        start = s.start / SR
        end = start + len(s.samples) / SR
        segs.append({"start": round(start, 3), "end": round(end, 3),
                     "ready": round(len(audio) / SR, 3)})
        vad.pop()

    for k, s in enumerate(segs):
        s["id"] = k
    OUT.write_text(json.dumps({
        "wav": WAV.relative_to(ROOT).as_posix(), "sample_rate": SR,
        "duration": round(len(audio) / SR, 3),
        "vad": {"model": "silero_vad.onnx", "threshold": THRESHOLD,
                "min_silence": MIN_SILENCE, "min_speech": MIN_SPEECH, "max_speech": MAX_SPEECH},
        "segments": segs}, ensure_ascii=False, indent=1), encoding="utf-8")
    lens = [s["end"] - s["start"] for s in segs]
    print(f"{len(segs)} segments, speech {sum(lens):.1f}s, "
          f"len min/mean/max {min(lens):.2f}/{np.mean(lens):.2f}/{max(lens):.2f}s")


if __name__ == "__main__":
    main()
