"""NVIDIA Parakeet TDT 0.6B (English v2 / multilingual v3) via sherpa-onnx, int8.

Env PARAKEET_EN_VERSION = v2 (default, English-only, top of the HF Open ASR
Leaderboard) or v3 (25 European languages incl. English, auto language).
Model files: k2-fsa sherpa-onnx release "asr-models",
  sherpa-onnx-nemo-parakeet-tdt-0.6b-{v2,v3}-int8  (encoder/decoder/joiner + tokens.txt).
Runs in the parakeet/ venv (sherpa-onnx 2.0.4).
"""
import os
import pathlib

import numpy as np
import sherpa_onnx

HERE = pathlib.Path(__file__).resolve().parent
VERSION = os.environ.get("PARAKEET_EN_VERSION", "v2")
DIR = HERE / "models" / f"sherpa-onnx-nemo-parakeet-tdt-0.6b-{VERSION}-int8"
SR = 16000


class Adapter:
    def __init__(self, num_threads: int):
        self.num_threads = num_threads
        self.model = sherpa_onnx.OfflineRecognizer.from_transducer(
            encoder=str(DIR / "encoder.int8.onnx"),
            decoder=str(DIR / "decoder.int8.onnx"),
            joiner=str(DIR / "joiner.int8.onnx"),
            tokens=str(DIR / "tokens.txt"),
            num_threads=num_threads,
            sample_rate=SR,
            feature_dim=128,
            decoding_method="greedy_search",
            model_type="nemo_transducer",
            provider="cpu",
        )
        self.name = f"parakeet-tdt-0.6b-{VERSION} (sherpa-onnx int8)"

    def transcribe(self, audio) -> str:
        s = self.model.create_stream()
        s.accept_waveform(SR, np.ascontiguousarray(audio, dtype=np.float32))
        self.model.decode_stream(s)
        return s.result.text.strip()

    def info(self) -> dict:
        files = {f.name: f.stat().st_size for f in DIR.glob("*.onnx")}
        return {
            "model": f"nvidia/parakeet-tdt-0.6b-{VERSION}",
            "runtime": f"sherpa-onnx {sherpa_onnx.__version__}",
            "model_files_bytes": files,
            "model_size_mb": round(sum(files.values()) / 2**20, 1),
            "precision": "int8",
            "architecture": "FastConformer encoder + TDT transducer decoder, 0.6B",
            "decoding": "greedy",
            "threads": self.num_threads,
        }
