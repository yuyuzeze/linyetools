"""ReazonSpeech k2 v2 (Zipformer + RNN-T, char tokens) via sherpa-onnx.

Mirrors the official `reazonspeech.k2.asr` package (pkg/k2-asr):
  * sherpa_onnx.OfflineRecognizer.from_transducer(..., feature_dim=80,
    sample_rate=16000, decoding_method="greedy_search")
  * transcribe(): pad 0.9 s of silence on both sides, decode one stream.
Only differences: num_threads=4 (bench rule; official default is 1) and the
precision is selected per adapter file (this file: int8 encoder/decoder/joiner,
same as the official precision="int8"; adapter_fp32.py: fp32).
"""
import pathlib

import numpy as np
import sherpa_onnx

HERE = pathlib.Path(__file__).resolve().parent
MODEL_DIR = HERE / "models" / "reazonspeech-k2-v2"
EPOCHS = 99
PAD_SECONDS = 0.9
SR = 16000


class Adapter:
    precision = "int8"

    def __init__(self, num_threads: int):
        suffix = ".int8" if self.precision == "int8" else ""
        self.files = {
            "tokens": MODEL_DIR / "tokens.txt",
            "encoder": MODEL_DIR / f"encoder-epoch-{EPOCHS}-avg-1{suffix}.onnx",
            "decoder": MODEL_DIR / f"decoder-epoch-{EPOCHS}-avg-1{suffix}.onnx",
            "joiner": MODEL_DIR / f"joiner-epoch-{EPOCHS}-avg-1{suffix}.onnx",
        }
        self.num_threads = num_threads
        self.name = f"reazonspeech-k2-v2 (sherpa-onnx {self.precision})"
        self.rec = sherpa_onnx.OfflineRecognizer.from_transducer(
            tokens=str(self.files["tokens"]),
            encoder=str(self.files["encoder"]),
            decoder=str(self.files["decoder"]),
            joiner=str(self.files["joiner"]),
            num_threads=num_threads,
            sample_rate=SR,
            feature_dim=80,
            decoding_method="greedy_search",
            provider="cpu",
        )

    def transcribe(self, audio) -> str:
        audio = np.asarray(audio, dtype=np.float32)
        pad = int(PAD_SECONDS * SR)
        audio = np.pad(audio, pad_width=pad, mode="constant")
        stream = self.rec.create_stream()
        stream.accept_waveform(SR, audio)
        self.rec.decode_stream(stream)
        return stream.result.text.strip()

    def info(self) -> dict:
        return {
            "runtime": f"sherpa-onnx {sherpa_onnx.__version__} (onnxruntime CPU)",
            "precision": self.precision,
            "model": "reazon-research/reazonspeech-k2-v2",
            "model_files": {k: v.name for k, v in self.files.items()},
            "model_size_mb": round(sum(v.stat().st_size for v in self.files.values()) / 2**20, 1),
            "architecture": "Zipformer encoder + RNN-T (stateless transducer), character tokens, ~159M params",
            "decoding": "greedy_search, 0.9 s zero padding both sides (official reazonspeech.k2.asr defaults)",
            "num_threads": self.num_threads,
        }
