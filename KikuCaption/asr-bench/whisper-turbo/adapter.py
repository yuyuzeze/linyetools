"""whisper-large-v3-turbo via whisper.cpp (prebuilt whisper-server.exe, CPU).

The server is started once in __init__ (model loaded once) and killed at exit.
Each transcribe() call POSTs a 16 kHz mono 16-bit WAV to /inference.

Env overrides:
  WHISPER_TURBO_MODEL  model file name in ./models (default ggml-large-v3-turbo-q5_0.bin)
"""
import atexit
import io
import json
import os
import pathlib
import socket
import subprocess
import time
import urllib.request
import uuid
import wave

import numpy as np

HERE = pathlib.Path(__file__).resolve().parent
BIN = HERE / "bin" / "Release"
SERVER = BIN / "whisper-server.exe"
MODEL = HERE / "models" / os.environ.get("WHISPER_TURBO_MODEL", "ggml-large-v3-turbo-q5_0.bin")
ASR_LANG = os.environ.get("ASR_LANG", "ja")
RELEASE = "whisper.cpp b5907 (release v1.9.6), whisper-bin-x64.zip"

# Decoding settings (identical to kotoba-whisper agent): ja, transcribe, greedy
# (beam 1, best-of 1), temperature 0 with default fallback (+0.2 steps), no timestamps,
# no VAD, no prompt, no context between calls.
FORM = {
    "language": ASR_LANG,
    "translate": "false",
    "temperature": "0.0",
    "temperature_inc": "0.2",
    "best_of": "1",
    "beam_size": "1",
    "no_timestamps": "true",
    "response_format": "json",
    "vad": "false",
}


def _free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def _wav_bytes(audio):
    pcm = (np.clip(audio, -1.0, 1.0) * 32767.0).astype("<i2").tobytes()
    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(16000)
        w.writeframes(pcm)
    return buf.getvalue()


def _multipart(fields, wav):
    b = uuid.uuid4().hex
    parts = []
    for k, v in fields.items():
        parts.append(f'--{b}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode())
    parts.append(f'--{b}\r\nContent-Disposition: form-data; name="file"; filename="a.wav"\r\n'
                 f'Content-Type: audio/wav\r\n\r\n'.encode() + wav + b"\r\n")
    parts.append(f"--{b}--\r\n".encode())
    return b"".join(parts), f"multipart/form-data; boundary={b}"


class Adapter:
    def __init__(self, num_threads: int = 4):
        self.num_threads = num_threads
        self.port = _free_port()
        self.url = f"http://127.0.0.1:{self.port}/inference"
        self.log = open(HERE / "server.log", "w", encoding="utf-8", errors="replace")
        cmd = [str(SERVER), "-m", str(MODEL), "-t", str(num_threads), "-l", ASR_LANG,
               "-bo", "1", "-bs", "1", "-nt",
               "--host", "127.0.0.1", "--port", str(self.port)]
        self.proc = subprocess.Popen(cmd, cwd=str(BIN), stdout=self.log, stderr=subprocess.STDOUT,
                                     creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        atexit.register(self.close)
        deadline = time.time() + 300
        while True:
            if self.proc.poll() is not None:
                raise RuntimeError(f"whisper-server exited ({self.proc.returncode}), see server.log")
            try:
                with socket.create_connection(("127.0.0.1", self.port), timeout=0.5):
                    break
            except OSError:
                if time.time() > deadline:
                    raise RuntimeError("whisper-server did not start")
                time.sleep(0.2)
        self.name = f"whisper-large-v3-turbo ({MODEL.stem.replace('ggml-', '')}, whisper.cpp server)"

    def close(self):
        p = getattr(self, "proc", None)
        if p and p.poll() is None:
            p.kill()
            try:
                p.wait(5)
            except Exception:
                pass

    def transcribe(self, audio) -> str:
        if len(audio) < 1600:  # < 0.1 s
            return ""
        body, ctype = _multipart(FORM, _wav_bytes(np.asarray(audio, dtype=np.float32)))
        req = urllib.request.Request(self.url, data=body, headers={"Content-Type": ctype})
        with urllib.request.urlopen(req, timeout=600) as r:
            out = json.loads(r.read().decode("utf-8"))
        if "error" in out:
            raise RuntimeError(out["error"])
        return "".join(ln.strip() for ln in out.get("text", "").splitlines())

    def info(self) -> dict:
        return {
            "runtime": RELEASE + " -> whisper-server.exe, HTTP /inference",
            "model_file": MODEL.name,
            "model_size_mb": round(MODEL.stat().st_size / 2**20, 1),
            "precision": "q5_0 weights" if "q5_0" in MODEL.name else "f16 weights",
            "architecture": "attention encoder-decoder (Whisper large-v3 encoder, 4-layer decoder), 809M params",
            "decoding": "ja, transcribe, greedy (beam 1, best-of 1), temperature 0 + default fallback "
                        "(inc 0.2, entropy 2.4, logprob -1.0), no timestamps, no VAD, no prompt, no_context",
            "threads": self.num_threads,
        }
