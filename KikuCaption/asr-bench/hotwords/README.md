# Hotword / context-biasing bench

Stand-alone. It does not import KikuCaption. Weights, the virtualenv and audio stay
outside git (see `asr-bench/.gitignore` and `.gitignore` here).

Question: can local Parakeet (`nvidia/parakeet-tdt_ctc-0.6b-ja`, the CTC int8
sherpa-onnx export the app uses) bias a short list of names and terms, and if not,
which CPU runtime on Windows can?

## Layout

| Path | What |
|---|---|
| `hotwords_136.txt` | 12 terms the current CTC pass misses on the 5 min podcast |
| `hotwords_negative.txt` | Terms that do not occur in that reference |
| `hotwords_chohyo.txt` | 帳票 / 帳票ID / 様式 / CSV / OCR |
| `references/chohyo_snippets.json` | Three meeting cuts and a hand-corrected reference |
| `probe_sherpa.py` | Does sherpa-onnx 2.0.4 honour hotwords on this CTC model? |
| `ctc_decode.py` | Prefix beam search over CTC log-probs, with a completing-phrase bonus |
| `tdt_decode.py` | Greedy and a small modified beam on the TDT joint |
| `run_bench.py` | CER, hotword recall, false insertions, RTF, size, RSS |
| `results/probe_sherpa.json` | Sherpa rejection / identical-transcript probe |
| `results/summary.json` | Numbers behind `REPORT.md` |
| `results/tokenisation.json` | How each phrase was cut into SentencePiece ids |

## One-time setup (PowerShell)

Python 3.13. Audio and the CTC export are expected here (override with env vars
`KIKU_WAV_5MIN`, `KIKU_WAV_MEETING`, `KIKU_CTC_MODEL`, `KIKU_TDT_MODEL`):

- `C:\Users\yuyuzeze\Desktop\testdata\kiku-models\136_5min.wav`
- `C:\Users\yuyuzeze\Desktop\testdata\kiku-models\2026-11-05 10-37-14.wav`
- `C:\Users\yuyuzeze\Desktop\testdata\kiku-models\sherpa\parakeet-tdt_ctc-0.6b-ja-int8\`
- TDT int8 (not used by the app): `...\kiku-models\onnx-asr-tdt-int8\`
  from `OpenVoiceOS/nvidia-parakeet-tdt_ctc-0.6b-ja-onnx`
  (`encoder-model.int8.onnx`, `decoder_joint-model.int8.onnx`, `vocab.txt`, `config.json`)

```
cd KikuCaption\asr-bench\hotwords
python -m venv .venv
.\.venv\Scripts\python.exe -m pip install --no-cache-dir numpy==2.2.6 psutil pygtrie onnxruntime==1.32.0 sherpa-onnx==2.0.4 onnx-asr==0.13.0
.\.venv\Scripts\python.exe -m pip install --no-cache-dir --no-deps pyctcdecode==0.5.0
.\.venv\Scripts\python.exe probe_sherpa.py
.\.venv\Scripts\python.exe run_bench.py --calibrate
.\.venv\Scripts\python.exe run_bench.py
```

`pyctcdecode` is installed with `--no-deps` because its pin wants NumPy 1.x, which has
no Windows wheel for Python 3.13. KenLM is not installed; the hotword beam does not need it.

`onnxruntime` 1.32 is required for the TDT int8 encoder. 1.22 raises
`ConvInteger` not implemented on `/pre_encode/conv/conv.0/Conv_quant`.

Threads are fixed at 4. Segments are `asr-bench/data/segments.json` (same Silero cuts as the app bench). CTC log-probs use onnx-asr's `nemo80` frontend (80-dim log-mel, per-feature norm), not sherpa's own fbank, so the ORT greedy row is the baseline for every ORT hotword row. The sherpa greedy row is the app's frontend.

## What was not runnable here

- No sherpa-format encoder/decoder/joiner export of this Japanese TDT head exists, and the official export script writes the CTC branch only. NeMo was not installed (multi-GB PyTorch stack, C: had about 14 GB free).
- `parakeet-rs` / `transcribe-rs` were not executed: `rustc` is not on PATH.
- GPU phrase-boosting inside NeMo was not executed. The mechanism is described in `REPORT.md`.
