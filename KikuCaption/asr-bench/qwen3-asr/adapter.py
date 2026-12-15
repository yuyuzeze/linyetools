"""Qwen3-ASR-0.6B via the official `qwen-asr` package, transformers backend, CPU.

Env overrides (for experiments only; defaults are what the benchmark uses):
  QWEN3ASR_DTYPE = float32 | bfloat16
"""
import os
import pathlib
import re

import numpy as np
import torch

HERE = pathlib.Path(__file__).resolve().parent
MODEL_DIR = HERE / "models" / "Qwen3-ASR-0.6B"
os.environ.setdefault("HF_HOME", str(HERE / "models" / "hf-cache"))
os.environ.setdefault("HF_HUB_OFFLINE", "1")

DEFAULT_DTYPE = "bfloat16"
MAX_NEW_TOKENS = 256
_TAG_RE = re.compile(r"^\s*language\s+\w+\s*<asr_text>", re.I)


class Adapter:
    def __init__(self, num_threads: int):
        torch.set_num_threads(num_threads)
        from qwen_asr import Qwen3ASRModel
        import qwen_asr
        import transformers

        self.dtype_name = os.environ.get("QWEN3ASR_DTYPE", DEFAULT_DTYPE)
        dtype = getattr(torch, self.dtype_name)
        self.model = Qwen3ASRModel.from_pretrained(
            str(MODEL_DIR),
            dtype=dtype,
            device_map="cpu",
            max_inference_batch_size=1,
            max_new_tokens=MAX_NEW_TOKENS,
        )
        self.num_threads = num_threads
        self.versions = {"qwen-asr": qwen_asr.__version__ if hasattr(qwen_asr, "__version__") else "0.0.6",
                         "transformers": transformers.__version__, "torch": torch.__version__}
        self.name = f"Qwen3-ASR-0.6B (qwen-asr transformers backend, CPU {self.dtype_name})"

    def transcribe(self, audio) -> str:
        audio = np.asarray(audio, dtype=np.float32)
        if audio.size < 1600:  # < 0.1 s
            return ""
        res = self.model.transcribe(audio=(audio, 16000), language={"ja": "Japanese", "en": "English"}[os.environ.get("ASR_LANG", "ja")])
        text = res[0].text if res else ""
        text = _TAG_RE.sub("", text)  # safety: language is forced, but strip any tag anyway
        return text.replace("<asr_text>", "").strip()

    def info(self) -> dict:
        size = sum(f.stat().st_size for f in MODEL_DIR.glob("*") if f.is_file())
        return {
            "runtime": "qwen-asr (transformers backend) " + ", ".join(f"{k} {v}" for k, v in self.versions.items()),
            "precision": self.dtype_name,
            "model_files": ["models/Qwen3-ASR-0.6B/model.safetensors (+tokenizer/config)"],
            "model_size_mb": round(size / 2**20, 1),
            "architecture": "LLM-based ASR: audio encoder + Qwen3-0.6B LLM decoder (autoregressive, greedy)",
            "decoding": f"greedy (do_sample=False), forced language={os.environ.get('ASR_LANG', 'ja')}, max_new_tokens={MAX_NEW_TOKENS}, batch=1, no forced aligner",
            "threads": self.num_threads,
        }
