# Qwen3-ASR-0.6B (qwen-asr, transformers backend, CPU)

## What it is
- Model: [Qwen/Qwen3-ASR-0.6B](https://huggingface.co/Qwen/Qwen3-ASR-0.6B)
- Architecture: an LLM-based ASR. An audio encoder feeds a Qwen3 (0.6B) LLM decoder, which decodes autoregressively. The prompt is a chat template with the audio, followed by `language Japanese<asr_text>`.
- Runtime: the official `qwen-asr` pip package 0.0.6 with its **transformers backend** (`Qwen3ASRModel.from_pretrained`). Also used: transformers 4.57.6, torch 2.15.0+cpu, accelerate 1.12.0, numpy, psutil.
- Why not vLLM: the faster vLLM backend (`Qwen3ASRModel.LLM`, `qwen-asr[vllm]`) and the official streaming mode, which only works with vLLM, need Linux and a GPU. They are not practical on Windows CPU. Streaming is simulated here by `common/stream_sim.py` re-decoding the audio received so far.

## Model files
`models/Qwen3-ASR-0.6B/` (git-ignored), downloaded with `huggingface_hub.snapshot_download`:
- `model.safetensors` 1,876 MB (bf16 weights)
- tokenizer, config and preprocessor files, about 4.5 MB
- Total: about 1.8 GB on disk

## Precision / decoding
- **bfloat16** on CPU (`dtype=torch.bfloat16, device_map="cpu"`). I compared it with float32 on the first 6 segments. The text was identical. bfloat16 was about 10–35 % faster on the longer segments (for example 16.2 s vs 24.2 s for 15.4 s of audio). It also loads faster (12 s vs 21 s). The Ryzen 7700 (Zen 4) has AVX512-BF16. You can override the precision with env `QWEN3ASR_DTYPE=float32`.
- Greedy decoding (the model's generation_config has `do_sample=False`), `max_new_tokens=256`, batch 1.
- Language is forced to `language="Japanese"`, so the model outputs plain text. The adapter still strips any `language X<asr_text>` prefix as a safeguard.
- The package's built-in `detect_and_fix_repetitions` post-processing is left on (that is the official behaviour).
- No forced aligner and no timestamps. No model VAD: segments come from `data/segments.json`.
- `torch.set_num_threads(4)` (plus OMP/MKL=4 set by stream_sim).

## Setup (from bench root)
```
py -3.12 -m venv qwen3-asr/.venv
qwen3-asr/.venv/Scripts/python.exe -m pip install --no-cache-dir torch --index-url https://download.pytorch.org/whl/cpu
qwen3-asr/.venv/Scripts/python.exe -m pip install --no-cache-dir numpy psutil qwen-asr
cd qwen3-asr
HF_HOME=$PWD/models/hf-cache .venv/Scripts/python.exe -c "from huggingface_hub import snapshot_download; snapshot_download('Qwen/Qwen3-ASR-0.6B', local_dir='models/Qwen3-ASR-0.6B')"
```
(`qwen-asr` also pulls gradio, flask, librosa, nagisa and similar packages that the adapter does not use.)

## Run (from bench root)
```
qwen3-asr/.venv/Scripts/python.exe common/stream_sim.py --adapter qwen3-asr/adapter.py --out results/qwen3-asr.json --threads 4
common/.venv/Scripts/python.exe common/score.py results/qwen3-asr.json
```
The adapter loads the model offline (`HF_HUB_OFFLINE=1`) from `models/Qwen3-ASR-0.6B`.

## Result (agent run, 4 other benchmarks running concurrently, so timings are noisy)
Full run with partials took about 5.5 min wall time. CER 15.92 %, CER-kana 13.58 %. rtf_final_only 0.65. Final decode per segment: mean 8.3 s, p50 8.9 s, p90 13.0 s, max 20.1 s (for 1.5–20 s segments). 18 partials ran and 262 were dropped. Load time 10 s, peak RSS 2.6 GB.

## Notes / problems
- It is slow on CPU. Decoding speed varied between 0.65× and 1.45× the audio duration across my runs (bf16) because other benchmarks were running at the same time, and each output token is an autoregressive step of a 0.6B LLM. With partials enabled the worker is saturated (busy_ratio about 1.0), so almost all partials are dropped.
- Harmless log noise from transformers on every call: "Setting `pad_token_id` to `eos_token_id`" and "generation flags are not valid: ['temperature']".
- The output contains Japanese punctuation (、。). Names and the show title are often written in katakana or misheard (カボリエヘム / カブリエーション for 深掘りFM).
