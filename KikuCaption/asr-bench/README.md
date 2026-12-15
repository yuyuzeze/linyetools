# asr-bench — Japanese / English ASR under simulated live captioning (CPU)

Stand-alone test bed. It does **not** use KikuCaption code. The comparison is in `REPORT.md`.

Weights, audio, virtualenvs and native binaries are not in git (see `.gitignore`).
Checked in: adapters, shared scripts, reference text, the VAD segment lists, and the
JSON/logs from the 2026-12-14 serial runs. `results/agent-runs/` is the earlier
parallel smoke test, not the official numbers.

## Layout

| Path | What |
|---|---|
| `data/136_5min.wav` | Japanese clip, **not in git**. First 5 min of 深掘りFM episode 136, 16 kHz mono s16 |
| `data/136_reference_full.txt`, `data/reference_5min.txt` | Japanese reference (whole episode / first 5 min) |
| `data/segments.json` | Streaming Silero-VAD segments for that clip (`common/make_segments.py`) |
| `data/en_5min.wav` | English clip, **not in git**. See below |
| `data/en_reference_full.txt`, `data/en_reference_5min.txt` | English reference |
| `data/segments_en.json` | VAD segments for the English clip (`wav` is `data/en_5min.wav`) |
| `common/stream_sim.py` | Live-caption simulator: one worker, partials every 1 s, final per utterance |
| `common/score.py`, `common/score_en.py` | Japanese CER / kana-CER, and English WER / CER |
| `<model>/` | `adapter.py`, `README.md`, run notes. `models/`, `bin/`, `.venv/` stay local |
| `results/<name>.json` | Metrics, per-utterance text and timings |

## Audio (download yourself)

Neither wav is in the repository. `testdata/136.mp3` and `data/en_dl/` from earlier notes are gone.

Japanese: use your own copy of 深掘りFM 第136回. English: NASA *Houston We Have a Podcast*
episode 403, “Positive Impacts” (public domain). Page and transcript:
<https://www.nasa.gov/podcasts/houston-we-have-a-podcast/positive-impacts/>.
Take 5 minutes starting at 0:36 (the station promo before that is not in the transcript).

From the bench root, with an ffmpeg that can decode the source (the minimal build in
`KikuCaption/tools/ffmpeg` cannot decode mp3):

```
ffmpeg -i 136.mp3 -t 300 -ar 16000 -ac 1 -c:a pcm_s16le data/136_5min.wav
ffmpeg -ss 36 -t 300 -i episode403.mp3 -ar 16000 -ac 1 -c:a pcm_s16le data/en_5min.wav
```

`data/segments.json` and `data/segments_en.json` already match these cuts. Rebuild them
only if the wav changes. That needs Silero VAD at `common/silero_vad.onnx`
(<https://github.com/snakers4/silero-vad>, file `silero_vad.onnx`) and `sherpa-onnx`:

```
py -3.12 -m venv common/.venv
common/.venv/Scripts/python.exe -m pip install --no-cache-dir numpy sherpa-onnx
common/.venv/Scripts/python.exe common/make_segments.py
common/.venv/Scripts/python.exe common/make_segments.py data/en_5min.wav data/segments_en.json
```

## Scoring venv

`score.py` needs `pykakasi`. `score_en.py` needs `jiwer` and `whisper-normalizer`.

```
common/.venv/Scripts/python.exe -m pip install --no-cache-dir pykakasi jiwer whisper-normalizer
```

## Models and one run

Python 3.12. Each `<model>/README.md` lists what to download and where it goes
(`<model>/models/`, git-ignored). Then, from the bench root:

```
<model>/.venv/Scripts/python.exe common/stream_sim.py --adapter <model>/adapter.py --out results/<model>.json --threads 4
common/.venv/Scripts/python.exe common/score.py results/<model>.json
```

English runs set `ASR_LANG=en` and `--segments data/segments_en.json` (see `run_en.sh`).
Official serial timings, after every model is installed:

```
bash run_all.sh
bash run_en.sh
```
