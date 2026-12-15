"""Process memory with one local model loaded versus two (the app loads only the selected
language's model; this shows what loading a second one would cost).

Each scenario runs in a fresh process: load the models, decode 10 s once (so lazily allocated
buffers exist), then report the working set / RSS. Usage:
  <venv python> multilang/mem_models.py            -> runs every scenario, prints JSON
"""
import json
import os
import pathlib
import subprocess
import sys
import wave

import numpy as np

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parent
JA = pathlib.Path(os.environ.get("ML_JA_DIR", r"C:\Users\yuyuzeze\Desktop\testdata\kiku-models\sherpa\parakeet-tdt_ctc-0.6b-ja-int8"))
SCENARIOS = {
    "ja": ["ja"],
    "en": ["en"],
    "zh": ["zh"],
    "ja+en": ["ja", "en"],
    "ja+zh": ["ja", "zh"],
    "en+zh": ["en", "zh"],
}


def load(kind):
    import sherpa_onnx
    if kind == "ja":
        return sherpa_onnx.OfflineRecognizer.from_nemo_ctc(
            model=str(JA / "model.int8.onnx"), tokens=str(JA / "tokens.txt"), num_threads=4)
    if kind == "en":
        d = HERE / "models" / "sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8"
        return sherpa_onnx.OfflineRecognizer.from_transducer(
            encoder=str(d / "encoder.int8.onnx"), decoder=str(d / "decoder.int8.onnx"),
            joiner=str(d / "joiner.int8.onnx"), tokens=str(d / "tokens.txt"), num_threads=4,
            feature_dim=128, model_type="nemo_transducer")
    d = HERE / "models" / "x-asr-hf"
    return sherpa_onnx.OfflineRecognizer.from_transducer(
        encoder=str(d / "encoder-epoch-99-avg-1.int8.onnx"), decoder=str(d / "decoder-epoch-99-avg-1.onnx"),
        joiner=str(d / "joiner-epoch-99-avg-1.int8.onnx"), tokens=str(d / "tokens.txt"), num_threads=4,
        model_type="transducer")


def child(kinds):
    import psutil
    with wave.open(str(ROOT / "data" / "en_5min.wav"), "rb") as w:
        audio = np.frombuffer(w.readframes(16000 * 10), dtype=np.int16).astype(np.float32) / 32768.0
    proc = psutil.Process()
    base = proc.memory_info().rss
    recs = [load(k) for k in kinds]
    for r in recs:
        s = r.create_stream()
        s.accept_waveform(16000, audio)
        r.decode_stream(s)
    info = proc.memory_info()
    print(json.dumps({"models": kinds, "rss_mb": round(info.rss / 2**20, 1),
                      "peak_wset_mb": round(getattr(info, "peak_wset", info.rss) / 2**20, 1),
                      "python_baseline_mb": round(base / 2**20, 1)}))


def main():
    if len(sys.argv) > 1 and sys.argv[1] == "--child":
        child(sys.argv[2].split("+"))
        return
    out = {}
    for name in SCENARIOS:
        r = subprocess.run([sys.executable, __file__, "--child", name], capture_output=True, text=True)
        out[name] = json.loads(r.stdout.strip().splitlines()[-1]) if r.returncode == 0 else {"error": r.stderr[-500:]}
        print(name, out[name], flush=True)
    (ROOT / "results" / "ml-memory.json").write_text(json.dumps(out, indent=1), encoding="utf-8")


if __name__ == "__main__":
    main()
