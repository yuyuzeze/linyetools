# parakeet — nvidia/parakeet-tdt_ctc-0.6b-ja (CPU, ONNX)

Hybrid FastConformer encoder (~0.6B params, trained on ReazonSpeech v2) with two decoders: TDT (token-and-duration transducer) and CTC. Japanese only. It outputs punctuation (、。).

## Why not NeMo / why not sherpa-onnx alone
The official runtime is NVIDIA NeMo. It is heavy and GPU/Linux-oriented, so it was not installed.
The k2-fsa sherpa-onnx export (`sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8`, from the GitHub release `asr-models`) is a single `model.int8.onnx` with the metadata
`comment = "Only the CTC branch is exported"`, so it cannot be used with `from_transducer(..., model_type="nemo_transducer")`.
No sherpa-format encoder/decoder/joiner export of this exact model exists. The HF repo `csukuangfj/...-fp16` is empty, and `ktat/...` is the DeNA dialogue fine-tune, which is different weights.
For the TDT branch I used the [onnx-asr](https://github.com/istupakov/onnx-asr) export
`OpenVoiceOS-Model-Exports/nvidia-parakeet-tdt_ctc-0.6b-ja-onnx`. It has the same weights, a FastConformer encoder plus a fused decoder_joint, and onnx-asr runs TDT greedy decoding on onnxruntime. This is the closest faithful CPU path to NeMo's TDT inference.

## Variants (env var `PARAKEET_VARIANT`)
| variant | result | runtime | files | size |
|---|---|---|---|---|
| `tdt-int8` (default, primary) | `results/parakeet.json` | onnx-asr 0.13.0 + onnxruntime 1.32.0 | `models/onnx-asr-tdt-int8/{encoder-model.int8.onnx, decoder_joint-model.int8.onnx, vocab.txt, config.json}` | 622 MB + 11 MB |
| `ctc-int8` (optional) | `results/parakeet-ctc.json` | sherpa-onnx 2.0.4 | `models/sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8/{model.int8.onnx, tokens.txt}` | 625 MB |

- Precision: int8 dynamic weight quantisation, as shipped. Both exports quantise the same way, and the encoders are about the same size.
- Decoding: greedy in both. TDT uses max_tokens_per_step=10. Features are 80-dim log-mel with per-feature normalisation.
- Threads: onnxruntime `intra_op_num_threads=num_threads` (4), `inter_op=1`. Sherpa uses `num_threads=4`.
- No VAD from the model: segments come from `data/segments.json`.
- **fp32 run was skipped**: the fp32 TDT encoder (`encoder-model.onnx_data`) is 2.47 GB. With it the folder would reach about 4 GB, and shared free disk had fallen to about 11 GB. To add it, download `encoder-model.onnx`, `encoder-model.onnx_data`, `decoder_joint-model.onnx` and `decoder_joint-model.onnx_data` from the same HF repo into a new dir and load it with `quantization=None`.

Total folder: ~1.3 GB models + ~0.2 GB venv.

## Setup (from bench root, Git Bash)
```
py -3.12 -m venv parakeet/.venv
parakeet/.venv/Scripts/python.exe -m pip install --no-cache-dir numpy psutil sherpa-onnx==2.0.4 onnx-asr==0.13.0 onnxruntime==1.32.0
# CTC (sherpa-onnx)
cd parakeet/models
curl -L -O https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8.tar.bz2
tar xjf sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8.tar.bz2 && rm sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8.tar.bz2
# TDT (onnx-asr)
mkdir -p onnx-asr-tdt-int8
B=https://huggingface.co/OpenVoiceOS-Model-Exports/nvidia-parakeet-tdt_ctc-0.6b-ja-onnx/resolve/main
for f in config.json vocab.txt decoder_joint-model.int8.onnx encoder-model.int8.onnx; do curl -L -o onnx-asr-tdt-int8/$f $B/$f; done
```
(`onnx` was also pip-installed, but only to inspect the model metadata. It is not needed at runtime.)

## Run (from bench root)
```
parakeet/.venv/Scripts/python.exe common/stream_sim.py --adapter parakeet/adapter.py --out results/parakeet.json --threads 4
PARAKEET_VARIANT=ctc-int8 parakeet/.venv/Scripts/python.exe common/stream_sim.py --adapter parakeet/adapter.py --out results/parakeet-ctc.json --threads 4
common/.venv/Scripts/python.exe common/score.py results/parakeet.json
common/.venv/Scripts/python.exe common/score.py results/parakeet-ctc.json
```
(In PowerShell: `$env:PARAKEET_VARIANT="ctc-int8"` before the second command.)

## Problems met
- The sherpa-onnx export is CTC-only (see above), so the TDT branch needs onnx-asr.
- `onnx_asr.load_model("<abs path>")` raises `ModelNotSupportedError`: a local dir must be passed as `path=` (with `model=None`, so the type is read from `config.json`) or start with `./`.
- TDT decoding loops over tokens in Python (one decoder_joint call per step). It is about 2x slower than CTC per utterance on this CPU.

## Results (noisy: 4 other benchmarks were running at the same time)
| run | CER | CER-kana | RTF (finals) | final latency p50 / p90 | partials run / dropped | peak RSS |
|---|---|---|---|---|---|---|
| TDT int8 (`parakeet.json`) | 20.82 % (S108 D261 I65) | 17.51 % | 0.202 | 4.15 / 5.69 s | 157 / 123 | 1039 MB |
| CTC int8 (`parakeet-ctc.json`) | 16.59 % (S88 D205 I53) | 14.50 % | 0.075 | 1.55 / 2.21 s | 271 / 9 | 946 MB |

Observations:
- TDT gives cleaner, better-punctuated text (adds 、。 and often a trailing 。 even mid-sentence at segment cuts). It drops more fillers, back-channels and overlapping second-speaker speech (ですね, ありがとうございます, よろしくお願いします), which the reference contains, so it has more deletions. It also drops some words (数理生物学 → 生物学).
- CTC keeps more words, but its punctuation is sparse and it has more phonetic garbles (lド, xット, イxジt).
- No hallucinations, repeats or empty outputs in either run.
- I checked the onnx-asr TDT greedy loop against NeMo's: emit argmax token, advance by the predicted duration, max 10 symbols per frame. It matches.
