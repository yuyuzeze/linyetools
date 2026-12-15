"""Probe sherpa-onnx 2.0.4 hotword behaviour on the Japanese NeMo CTC model.

Hotword requests call exit() inside sherpa, so each request runs in a child
process. The parent only compares successful greedy transcripts.
"""
import json
import os
import pathlib
import subprocess
import sys
import textwrap

HERE = pathlib.Path(__file__).resolve().parent
MODEL = pathlib.Path(os.environ.get(
    "KIKU_CTC_MODEL",
    r"C:\Users\yuyuzeze\Desktop\testdata\kiku-models\sherpa\parakeet-tdt_ctc-0.6b-ja-int8"))
WAV = pathlib.Path(os.environ.get(
    "KIKU_WAV_5MIN",
    r"C:\Users\yuyuzeze\Desktop\testdata\kiku-models\136_5min.wav"))
SEGMENTS = HERE.parent / "data" / "segments.json"
OUT = HERE / "results" / "probe_sherpa.json"

CHILD = r"""
import json, sys, wave
import numpy as np
import sherpa_onnx
from sherpa_onnx.lib._sherpa_onnx import OfflineRecognizer as _Recognizer

mode = sys.argv[1]
model = sys.argv[2]
tokens = sys.argv[3]
wav_path = sys.argv[4]
start = float(sys.argv[5])
end = float(sys.argv[6])
hot_path = sys.argv[7]

def audio():
    with wave.open(wav_path, "rb") as w:
        sr = w.getframerate()
        a, b = int(start * sr), int(end * sr)
        w.setpos(a)
        frames = w.readframes(b - a)
    return np.frombuffer(frames, dtype=np.int16).astype(np.float32) / 32768.0

def greedy_rec():
    return sherpa_onnx.OfflineRecognizer.from_nemo_ctc(
        model=model, tokens=tokens, num_threads=4, sample_rate=16000,
        feature_dim=80, decoding_method="greedy_search", provider="cpu")

def run(rec, hotwords=None):
    s = rec.create_stream() if hotwords is None else rec.create_stream(hotwords=hotwords)
    s.accept_waveform(16000, audio())
    rec.decode_stream(s)
    return s.result.text

if mode == "greedy":
    rec = greedy_rec()
    print(json.dumps({"text": run(rec), "text2": run(rec)}, ensure_ascii=False))
elif mode == "greedy_score_only":
    cfg = sherpa_onnx.OfflineRecognizerConfig()
    cfg.feat_config.sampling_rate = 16000
    cfg.feat_config.feature_dim = 80
    cfg.model_config.nemo_ctc.model = model
    cfg.model_config.tokens = tokens
    cfg.model_config.num_threads = 4
    cfg.model_config.provider = "cpu"
    cfg.model_config.model_type = "nemo_ctc"
    cfg.decoding_method = "greedy_search"
    cfg.hotwords_file = ""
    cfg.hotwords_score = 2.0
    rec = _Recognizer(cfg)
    s = rec.create_stream()
    s.accept_waveform(16000, audio())
    rec.decode_stream(s)
    print(json.dumps({"text": s.result.text}, ensure_ascii=False))
elif mode == "stream_hotwords":
    rec = greedy_rec()
    text = run(rec, hotwords="今 井 智 章/エ グ ジ ッ ト")
    print(json.dumps({"text": text}, ensure_ascii=False))
elif mode == "stream_empty":
    rec = greedy_rec()
    text = run(rec, hotwords="")
    print(json.dumps({"text": text}, ensure_ascii=False))
elif mode == "file_greedy":
    cfg = sherpa_onnx.OfflineRecognizerConfig()
    cfg.feat_config.sampling_rate = 16000
    cfg.feat_config.feature_dim = 80
    cfg.model_config.nemo_ctc.model = model
    cfg.model_config.tokens = tokens
    cfg.model_config.num_threads = 4
    cfg.model_config.provider = "cpu"
    cfg.model_config.model_type = "nemo_ctc"
    cfg.decoding_method = "greedy_search"
    cfg.hotwords_file = hot_path
    cfg.hotwords_score = 1.5
    rec = _Recognizer(cfg)
    s = rec.create_stream()
    s.accept_waveform(16000, audio())
    rec.decode_stream(s)
    print(json.dumps({"text": s.result.text}, ensure_ascii=False))
elif mode == "file_beam":
    cfg = sherpa_onnx.OfflineRecognizerConfig()
    cfg.feat_config.sampling_rate = 16000
    cfg.feat_config.feature_dim = 80
    cfg.model_config.nemo_ctc.model = model
    cfg.model_config.tokens = tokens
    cfg.model_config.num_threads = 4
    cfg.model_config.provider = "cpu"
    cfg.model_config.model_type = "nemo_ctc"
    cfg.decoding_method = "modified_beam_search"
    cfg.max_active_paths = 4
    cfg.hotwords_file = hot_path
    cfg.hotwords_score = 1.5
    rec = _Recognizer(cfg)
    s = rec.create_stream()
    s.accept_waveform(16000, audio())
    rec.decode_stream(s)
    print(json.dumps({"text": s.result.text}, ensure_ascii=False))
else:
    raise SystemExit("unknown mode " + mode)
"""


def _run(mode, hot_path, start, end):
    proc = subprocess.run(
        [sys.executable, "-c", CHILD, mode, str(MODEL / "model.int8.onnx"),
         str(MODEL / "tokens.txt"), str(WAV), str(start), str(end), str(hot_path)],
        capture_output=True, text=True, encoding="utf-8", errors="replace",
    )
    stdout = (proc.stdout or "").strip()
    parsed = None
    if stdout:
        try:
            parsed = json.loads(stdout.splitlines()[-1])
        except json.JSONDecodeError:
            parsed = None
    return {
        "mode": mode,
        "returncode": proc.returncode,
        "stdout": stdout[-2000:],
        "stderr": (proc.stderr or "")[-2000:],
        "parsed": parsed,
    }


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    segs = json.loads(SEGMENTS.read_text(encoding="utf-8"))["segments"]
    seg = segs[0]
    hot = HERE / "work" / "probe_hotwords.txt"
    hot.parent.mkdir(parents=True, exist_ok=True)
    hot.write_text("今 井 智 章\nエ グ ジ ッ ト\n", encoding="utf-8")
    modes = [
        "greedy",
        "greedy_score_only",
        "stream_hotwords",
        "stream_empty",
        "file_greedy",
        "file_beam",
    ]
    rows = []
    for mode in modes:
        print(f"probe {mode} ...", flush=True)
        row = _run(mode, hot, seg["start"], seg["end"])
        rows.append(row)
        err = (row["stderr"] or "").replace("\n", " | ")[-300:]
        print(f"  rc={row['returncode']} {err}", flush=True)
    base = rows[0]["parsed"]["text"] if rows[0]["parsed"] else None
    score_only = rows[1]["parsed"]["text"] if rows[1]["parsed"] else None
    out = {
        "model": str(MODEL),
        "segment": {"start": seg["start"], "end": seg["end"]},
        "runs": rows,
        "greedy_twice_identical": bool(
            rows[0]["parsed"] and rows[0]["parsed"]["text"] == rows[0]["parsed"]["text2"]),
        "empty_hotwords_file_matches_greedy": base is not None and base == score_only,
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(out, ensure_ascii=False, indent=1), encoding="utf-8")
    print(f"wrote {OUT}", flush=True)


if __name__ == "__main__":
    main()
