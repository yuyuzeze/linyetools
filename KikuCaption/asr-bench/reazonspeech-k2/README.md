# reazonspeech-k2 — reazon-research/reazonspeech-k2-v2 via sherpa-onnx (CPU)

## What
- Model: `reazon-research/reazonspeech-k2-v2` (Hugging Face), Japanese.
- Architecture: Zipformer encoder + stateless RNN-T transducer (k2/icefall), character tokens (`tokens.txt`), about 159M params.
- Runtime: `sherpa-onnx` 2.0.4 (pip, bundled onnxruntime CPU). Also in the venv: numpy 2.5.5, psutil 7.2.2, huggingface_hub 2.7.0 (download only).
- Inference path: the same as the official `reazonspeech.k2.asr` package (GitHub `reazon-research/ReazonSpeech`, `pkg/k2-asr`):
  `sherpa_onnx.OfflineRecognizer.from_transducer(tokens, encoder, decoder, joiner, sample_rate=16000, feature_dim=80, decoding_method="greedy_search", provider="cpu")`,
  and `transcribe()` pads 0.9 s of zero samples on both sides, then decodes one stream. The official package is not installed because it pulls in librosa/soundfile for I/O only. The adapter copies its two relevant pieces: the recognizer config and the padding.
  The only deviation is `num_threads=4` (bench rule; the official default is 1).
- No VAD from the model. Each segment from `data/segments.json` is decoded as given. The longest segment is about 20 s, under the model card's ~30 s limit.

## Files and precision
| Variant | Adapter | Files (`models/reazonspeech-k2-v2/`) | Size |
|---|---|---|---|
| int8 (primary, official `precision="int8"`) | `adapter.py` | `encoder/decoder/joiner-epoch-99-avg-1.int8.onnx` + `tokens.txt` | 153 MB |
| fp32 (official default `precision="fp32"`) | `adapter_fp32.py` | `encoder/decoder/joiner-epoch-99-avg-1.onnx` + `tokens.txt` | 588 MB |

The folder holds about 740 MB of models (both variants) plus the venv.

## Setup (from bench root, Git Bash)
```
py -3.12 -m venv reazonspeech-k2/.venv
reazonspeech-k2/.venv/Scripts/python.exe -m pip install --no-cache-dir numpy psutil sherpa-onnx huggingface_hub
HF_HOME=reazonspeech-k2/models/hf-cache reazonspeech-k2/.venv/Scripts/python.exe -c "from huggingface_hub import snapshot_download; snapshot_download('reazon-research/reazonspeech-k2-v2', local_dir='reazonspeech-k2/models/reazonspeech-k2-v2')"
```

## Run
```
reazonspeech-k2/.venv/Scripts/python.exe common/stream_sim.py --adapter reazonspeech-k2/adapter.py      --out results/reazonspeech-k2.json      --threads 4
reazonspeech-k2/.venv/Scripts/python.exe common/stream_sim.py --adapter reazonspeech-k2/adapter_fp32.py --out results/reazonspeech-k2-fp32.json --threads 4
common/.venv/Scripts/python.exe common/score.py results/reazonspeech-k2.json
common/.venv/Scripts/python.exe common/score.py results/reazonspeech-k2-fp32.json
```

## Results (noisy timings: 4 other agents were running at the same time)
| | int8 | fp32 |
|---|---|---|
| CER / kana-CER | 29.41 % / 27.14 % (S70 D494 I25) | 28.80 % / 26.76 % (S81 D439 I63) |
| RTF (finals) | 0.038 | 0.068 |
| final latency mean / p90 | 0.87 / 1.26 s | 1.45 / 2.07 s |
| peak RSS | 557 MB | 1120 MB |
| load | 3.8 s | 4.8 s |

## Quirks and problems
- **Sentence dropping (the main error source; deletions are about 85 % of errors).** In segments longer than about 8 s, the model often outputs only one or two "caption-sized" sentences and silently skips the rest. Usually the earlier part of the segment is lost. Example: seg 0 (15.4 s) loses "今日はですね今井さんをゲストにお呼びして収録…", which the model does recognise when given a 5 s slice (and in the partials). The same happens with int8 and fp32. It does not depend on input gain (×0.5 and ×2 were tested), and sherpa-onnx `blank_penalty` 1–3 does not recover it (only a few words come back). This is probably inherited from the ReazonSpeech training data (short TV-caption utterances). Shorter segmentation would help, but segmentation is fixed by the bench, so no sub-chunking is done here. `probe.py` reproduces this.
- The text it does produce is accurate. Output has no punctuation (plain characters), with full-width/half-width mixing such as `C＋＋` and `Cプラスプラス`. No hallucinations or repeats were seen. There were no empty finals.
