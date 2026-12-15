"""kotoba-whisper-v2.0 via whisper.cpp (whisper-server.exe, prebuilt Windows CPU release).

The server is started once in __init__ (model stays loaded) and killed at exit.
Each transcribe() call POSTs a 16 kHz mono 16-bit WAV to /inference.

Env overrides:
    KOTOBA_GGML   model file name inside models/ (default ggml-kotoba-whisper-v2.0-q5_0.bin)
"""
import atexit
import io
import os
import pathlib
import socket
import subprocess
import time
import wave

import numpy as np
import requests

HERE = pathlib.Path(__file__).resolve().parent
SERVER = HERE / "bin" / "Release" / "whisper-server.exe"
MODEL_FILE = os.environ.get("KOTOBA_GGML", "ggml-kotoba-whisper-v2.0-q5_0.bin")
MODEL = HERE / "models" / MODEL_FILE
SR = 16000


def _free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def _to_wav_bytes(audio):
    pcm = np.clip(np.asarray(audio, dtype=np.float32), -1.0, 1.0)
    pcm = (pcm * 32767.0).astype("<i2")
    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(SR)
        w.writeframes(pcm.tobytes())
    return buf.getvalue()


class Adapter:
    def __init__(self, num_threads: int):
        self.num_threads = num_threads
        self.port = _free_port()
        self.url = f"http://127.0.0.1:{self.port}/inference"
        self.cmd = [
            str(SERVER),
            "-m", str(MODEL),
            "-t", str(num_threads),
            "-p", "1",
            "-l", "ja",
            "-bs", "1",          # beam size 1 -> greedy sampling strategy
            "-bo", "1",          # best-of 1
            "-nt",               # no timestamps
            "--host", "127.0.0.1",
            "--port", str(self.port),
        ]
        self.log = open(HERE / "server.log", "w", encoding="utf-8", errors="replace")
        self.proc = subprocess.Popen(self.cmd, stdout=self.log, stderr=subprocess.STDOUT,
                                     cwd=str(SERVER.parent))
        atexit.register(self.close)
        self.session = requests.Session()
        deadline = time.time() + 180
        while True:
            if self.proc.poll() is not None:
                raise RuntimeError(f"whisper-server exited (code {self.proc.returncode}); see server.log")
            try:
                r = self.session.get(f"http://127.0.0.1:{self.port}/", timeout=2)
                if r.status_code < 500:
                    break
            except requests.RequestException:
                pass
            if time.time() > deadline:
                raise RuntimeError("whisper-server did not start in time")
            time.sleep(0.2)
        # warm-up (not timed by the simulator)
        self.transcribe(np.zeros(SR, dtype=np.float32))

    name = "kotoba-whisper-v2.0 (whisper.cpp ggml)"

    def transcribe(self, audio) -> str:
        files = {"file": ("audio.wav", _to_wav_bytes(audio), "audio/wav")}
        data = {
            "language": "ja",
            "translate": "false",
            "response_format": "json",
            "temperature": "0.0",
            "temperature_inc": "0.2",   # whisper.cpp default fallback, left as is
            "beam_size": "1",
            "best_of": "1",
            "no_timestamps": "true",
            "no_context": "true",
            "prompt": "",
        }
        r = self.session.post(self.url, files=files, data=data, timeout=600)
        r.raise_for_status()
        js = r.json()
        if "error" in js:
            raise RuntimeError(js["error"])
        return js.get("text", "").replace("\n", "").strip()

    def info(self) -> dict:
        return {
            "runtime": "whisper.cpp 1.9.6 prebuilt release b5907 (whisper-bin-x64.zip), whisper-server.exe",
            "model": "kotoba-tech/kotoba-whisper-v2.0 (ggml: kotoba-tech/kotoba-whisper-v2.0-ggml)",
            "model_files": [MODEL.name],
            "model_size_bytes": MODEL.stat().st_size if MODEL.exists() else None,
            "precision": "q5_0" if "q5_0" in MODEL.name else "f16",
            "architecture": "attention encoder-decoder (distil-Whisper: large-v3 encoder, 2-layer decoder), 756M params",
            "decoding": "lang=ja, transcribe, greedy (beam 1, best_of 1), temperature 0 + default fallback inc 0.2, "
                        "no timestamps, no prompt, no context, no VAD",
            "threads": self.num_threads,
            "server_cmd": " ".join(self.cmd[1:]),
        }

    def close(self):
        p = getattr(self, "proc", None)
        if p and p.poll() is None:
            p.kill()
            try:
                p.wait(timeout=10)
            except Exception:
                pass
        try:
            self.log.close()
        except Exception:
            pass
