# kotoba-whisper-v2.0 (whisper.cpp, CPU)

| | |
|---|---|
| Model | `kotoba-tech/kotoba-whisper-v2.0`: distilled Whisper — full large-v3 encoder (32 layers) + 2-layer decoder, 756M params, trained on ReazonSpeech |
| Architecture | attention encoder-decoder (seq2seq), autoregressive decoding |
| Runtime | whisper.cpp prebuilt Windows CPU release **b5907** (`whisper-bin-x64.zip`), `bin/Release/whisper-server.exe`; CPU backend auto-selected (AVX512/VNNI), OpenMP. Same release and flags as `whisper-turbo/` |
| Model files (HF `kotoba-tech/kotoba-whisper-v2.0-ggml`) | primary `models/ggml-kotoba-whisper-v2.0-q5_0.bin` (538 MB, q5_0); optional `models/ggml-kotoba-whisper-v2.0.bin` (1.52 GB, f16) |
| Python | venv `.venv` (Python 3.12): numpy, psutil, requests |

## How it works

`adapter.py` starts `whisper-server.exe` once (model stays loaded, free localhost port, log in
`server.log`) and kills it at exit. Each `transcribe()` POSTs the audio as a 16 kHz mono WAV to
`/inference` and returns the plain text.

Decoding (identical to `whisper-turbo/`): language `ja`, transcribe, greedy (beam 1, best-of 1),
temperature 0 with the default +0.2 fallback, no timestamps, no prompt, no context between
calls, no whisper.cpp VAD, 4 threads.

Model switch: env `KOTOBA_GGML=<file in models/>` (default q5_0).

## Setup (from bench root, Git Bash)

```
py -3.12 -m venv kotoba-whisper/.venv
kotoba-whisper/.venv/Scripts/python.exe -m pip install --no-cache-dir numpy psutil requests
mkdir -p kotoba-whisper/bin kotoba-whisper/models
(cd kotoba-whisper/bin && curl -L -o w.zip https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip && unzip -q w.zip && rm w.zip)
curl -L -o kotoba-whisper/models/ggml-kotoba-whisper-v2.0-q5_0.bin https://huggingface.co/kotoba-tech/kotoba-whisper-v2.0-ggml/resolve/main/ggml-kotoba-whisper-v2.0-q5_0.bin
curl -L -o kotoba-whisper/models/ggml-kotoba-whisper-v2.0.bin https://huggingface.co/kotoba-tech/kotoba-whisper-v2.0-ggml/resolve/main/ggml-kotoba-whisper-v2.0.bin
```

## Run

```
kotoba-whisper/.venv/Scripts/python.exe common/stream_sim.py --adapter kotoba-whisper/adapter.py --out results/kotoba-whisper.json --threads 4
KOTOBA_GGML=ggml-kotoba-whisper-v2.0.bin kotoba-whisper/.venv/Scripts/python.exe common/stream_sim.py --adapter kotoba-whisper/adapter.py --out results/kotoba-whisper-f16.json --threads 4
common/.venv/Scripts/python.exe common/score.py results/kotoba-whisper*.json
```
