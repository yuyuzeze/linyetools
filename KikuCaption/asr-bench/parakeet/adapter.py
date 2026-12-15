"""nvidia/parakeet-tdt_ctc-0.6b-ja adapter.

Variant chosen by env var PARAKEET_VARIANT:
  tdt-int8 (default) : TDT (transducer) branch, int8 ONNX, run with onnx-asr + onnxruntime.
                       The k2-fsa sherpa-onnx export of this model contains ONLY the CTC
                       branch, so the TDT branch comes from the onnx-asr export
                       OpenVoiceOS-Model-Exports/nvidia-parakeet-tdt_ctc-0.6b-ja-onnx.
  ctc-int8           : CTC branch, int8 ONNX, run with sherpa-onnx
                       (sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8).
"""
import os
import pathlib

import numpy as np

HERE = pathlib.Path(__file__).resolve().parent
MODELS = HERE / "models"
TDT_DIR = MODELS / "onnx-asr-tdt-int8"
CTC_DIR = MODELS / "sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8"
SR = 16000


class Adapter:
    def __init__(self, num_threads: int):
        self.variant = os.environ.get("PARAKEET_VARIANT", "tdt-int8")
        self.num_threads = num_threads
        if self.variant == "tdt-int8":
            import onnxruntime as rt
            import onnx_asr

            so = rt.SessionOptions()
            so.intra_op_num_threads = num_threads
            so.inter_op_num_threads = 1
            self.model = onnx_asr.load_model(
                None, path=str(TDT_DIR), quantization="int8", sess_options=so,
                providers=["CPUExecutionProvider"])
            self.name = "parakeet-tdt_ctc-0.6b-ja TDT (onnx-asr int8)"
            self._files = ["encoder-model.int8.onnx", "decoder_joint-model.int8.onnx", "vocab.txt"]
            self._dir = TDT_DIR
        elif self.variant == "ctc-int8":
            import sherpa_onnx

            self.model = sherpa_onnx.OfflineRecognizer.from_nemo_ctc(
                model=str(CTC_DIR / "model.int8.onnx"),
                tokens=str(CTC_DIR / "tokens.txt"),
                num_threads=num_threads,
                sample_rate=SR,
                feature_dim=80,
                decoding_method="greedy_search",
                provider="cpu",
            )
            self.name = "parakeet-tdt_ctc-0.6b-ja CTC (sherpa-onnx int8)"
            self._files = ["model.int8.onnx", "tokens.txt"]
            self._dir = CTC_DIR
        else:
            raise ValueError(f"unknown PARAKEET_VARIANT {self.variant!r}")

    def transcribe(self, audio) -> str:
        audio = np.ascontiguousarray(audio, dtype=np.float32)
        if self.variant == "tdt-int8":
            return self.model.recognize(audio, sample_rate=SR).strip()
        s = self.model.create_stream()
        s.accept_waveform(SR, audio)
        self.model.decode_stream(s)
        return s.result.text.strip()

    def info(self) -> dict:
        import importlib.metadata as md

        files = {f: (self._dir / f).stat().st_size for f in self._files}
        common = {
            "model": "nvidia/parakeet-tdt_ctc-0.6b-ja",
            "variant": self.variant,
            "model_dir": str(self._dir.relative_to(HERE)),
            "model_files_bytes": files,
            "model_size_mb": round(sum(files.values()) / 2**20, 1),
            "precision": "int8 (dynamic quantisation of weights)",
            "num_threads": self.num_threads,
            "language": "ja (monolingual model)",
            "decoding": "greedy",
        }
        if self.variant == "tdt-int8":
            return {**common,
                    "runtime": f"onnx-asr {md.version('onnx-asr')} + onnxruntime {md.version('onnxruntime')} (CPU)",
                    "architecture": "Hybrid FastConformer encoder, TDT (token-and-duration transducer) decoder used",
                    "source": "hf:OpenVoiceOS-Model-Exports/nvidia-parakeet-tdt_ctc-0.6b-ja-onnx",
                    "features": "80-dim log-mel, per-feature norm (onnx-asr nemo80 preprocessor)",
                    "max_tokens_per_step": 10}
        return {**common,
                "runtime": f"sherpa-onnx {md.version('sherpa-onnx')} (CPU)",
                "architecture": "Hybrid FastConformer encoder, CTC decoder used (export contains CTC branch only)",
                "source": "github k2-fsa/sherpa-onnx release asr-models"}
