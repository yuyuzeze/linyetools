# whisper-large-v3-turbo (whisper.cpp, CPU)

| | |
|---|---|
| Model | `openai/whisper-large-v3-turbo`: Whisper large-v3 encoder (32 layers) + 4-layer decoder, 809M params |
| Architecture | attention encoder-decoder (seq2seq), autoregressive decoding |
| Runtime | whisper.cpp prebuilt Windows CPU release **b5907** (current at test time; release `v1.9.6` has no binaries attached, `b5907` does), `whisper-bin-x64.zip`. Server: `bin/Release/whisper-server.exe`, CPU backend auto-selected `ggml-cpu-cascadelake.dll` (AVX512/VNNI), OpenMP |
| Model files (HF `ggerganov/whisper.cpp`) | primary `models/ggml-large-v3-turbo-q5_0.bin` (574,041,195 B = 547 MB, q5_0 weights); optional `models/ggml-large-v3-turbo.bin` (1,624,555,275 B = 1.55 GB, f16 weights) |
| Python | venv `.venv` (Python 3.12): numpy 2.5.5, psutil 7.2.2; nothing else (HTTP via urllib) |

## How it works

`adapter.py` starts `whisper-server.exe` once in `Adapter.__init__` (model loaded once, free
localhost port, log in `server.log`), and kills it via `atexit`. Each `transcribe()` writes the
float32 audio as a 16 kHz mono 16-bit WAV in memory and POSTs it to `/inference`
(`response_format=json`); the returned text is joined with segment newlines removed.
Clips shorter than 0.1 s return "".

Server command (built by the adapter):

```
whisper-server.exe -m models/ggml-large-v3-turbo-q5_0.bin -t 4 -l ja -bo 1 -bs 1 -nt --host 127.0.0.1 --port <free>
```

Per-request form fields: `language=ja translate=false temperature=0.0 temperature_inc=0.2 best_of=1 beam_size=1 no_timestamps=true vad=false response_format=json`.

Decoding settings (agreed to be identical to the kotoba-whisper run, which uses the same
whisper.cpp release and the same flags):
- language `ja`, task transcribe
- greedy (beam 1, best-of 1)
- temperature 0, whisper.cpp default fallback left on (+0.2 steps up to 1.0, entropy thold 2.4, logprob thold -1.0, no-speech thold 0.6)
- no timestamps in output, no whisper.cpp VAD, no initial prompt
- `no_context = true` (server default) -> nothing carried between calls; each request is independent
- 4 threads, flash attention on (server default)

Model switch: env `WHISPER_TURBO_MODEL=<file in models/>` (default q5_0).

## Setup (from bench root, Git Bash)

```
py -3.12 -m venv whisper-turbo/.venv
whisper-turbo/.venv/Scripts/python.exe -m pip install --no-cache-dir numpy psutil
mkdir -p whisper-turbo/bin whisper-turbo/models
(cd whisper-turbo/bin && curl -L -o w.zip https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip && unzip -q w.zip && rm w.zip)
curl -L -o whisper-turbo/models/ggml-large-v3-turbo-q5_0.bin https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin
# optional f16
curl -L -o whisper-turbo/models/ggml-large-v3-turbo.bin https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo.bin
```

## Run

```
whisper-turbo/.venv/Scripts/python.exe common/stream_sim.py --adapter whisper-turbo/adapter.py --out results/whisper-turbo.json --threads 4
common/.venv/Scripts/python.exe common/score.py results/whisper-turbo.json

# f16
WHISPER_TURBO_MODEL=ggml-large-v3-turbo.bin whisper-turbo/.venv/Scripts/python.exe common/stream_sim.py --adapter whisper-turbo/adapter.py --out results/whisper-turbo-f16.json --threads 4
common/.venv/Scripts/python.exe common/score.py results/whisper-turbo-f16.json
```

## Results (noisy: 4 other agents were running at the same time)

q5_0 (`results/whisper-turbo.json`): CER **15.64 %** (S48 D253 I25, ref 2085, auto cut), CER-kana 15.02 %.
load 2.9 s, peak RSS 824 MB (incl. server), rtf_final_only 1.63, busy_ratio 1.65,
final latency mean 138 s / p90 183 s, partials run 1, dropped 279.
Each call took 16-30 s, even for 1.5 s clips: whisper.cpp always runs the encoder on a
padded 30 s window, so decode time is nearly independent of clip length. On this CPU under
contention the model is far slower than real time, so almost every partial is dropped and
the backlog grows.

f16 (`results/whisper-turbo-f16.json`): CER **14.39 %** (S43 D235 I22, auto cut), CER-kana 13.90 %.
load 4.3 s, peak RSS 1826 MB, rtf_final_only 1.06, busy_ratio 1.11, final latency mean 35 s / p90 40 s,
partials run 2, dropped 278. Calls took 11-16 s each. f16 was faster than q5_0 in this run. That is probably
because the other agents were using less CPU during this run, and q5_0 also has to dequantize weights on the CPU.
The serial re-run will show which is really faster. The f16 text is almost the same as q5_0; it has the same
seg-16 collapse (`はい、という話でした。`) and gets "GitHub" right.

## Output quality notes / quirks

- **Collapsed segment**: seg 16 (20.1 s, the "パケットの中身…ヘッダー、ポインター…懐かしみを覚えました"
  passage) came out as only `はい、という段でした。`. Most of the 253 deletions come from this.
  The same thing can happen to any long segment; it's a known Whisper failure.
- No repetition loops were seen in the finals.
- Punctuation is **inconsistent**: most segments have none, but some (seg 9, 16, 18) have full
  `、。` punctuation. Some segments contain ASCII spaces between phrases (seg 13, 15). score.py removes both.
- Proper nouns: "深掘りFM" -> "サボリエヘム"/"深振り", "今井智章" -> "今井智亜紀", "GitHub" -> "キットハブ",
  "CVS" -> "CBS", "粘菌" -> "年金".
- Empty outputs: none.

## Problems met

- The `v1.9.6` GitHub release has no assets; the binaries are on the `b5907` release.
- The model must be loaded once, so the CLI (`whisper-cli.exe`, which reloads per call) was not used.
- Watch for orphaned `whisper-server.exe` if the Python process is hard-killed (atexit does not run then).
