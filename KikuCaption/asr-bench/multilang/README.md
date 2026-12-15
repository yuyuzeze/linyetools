# multilang — English and Chinese local models (sherpa-onnx 2.0.4, CPU)

Same live-caption simulation as the Japanese and English runs (`common/stream_sim.py`: Silero VAD
segments, partial every 1 s, final per segment, one worker, 4 threads). Results are in
`../results/ml-*.json`; the comparison and the choice are in `REPORT.md`.

Nothing here is used by the app at run time. Weights, audio and the virtualenv stay local
(`models/`, `dl/`, `*.wav` are git-ignored).

## Files

| Path | What |
|---|---|
| `fetch.sh` | Downloads the candidate models (k2-fsa `asr-models` release) and the source audio |
| `prep_zh.py` | Cuts the two Chinese clips and writes their references |
| `adapter.py` | One `stream_sim` adapter for every candidate (`ML_MODEL`, `ML_LANG`, `ML_HOTWORDS`) |
| `score_zh.py` | Chinese CER (MER on code-switched speech) |
| `hotword_recall.py` | Hotword recall and false insertions |
| `hotwords_*.txt` | Hotword lists and the negative controls |
| `mem_models.py` | Memory with one versus two local models loaded |
| `summary.py` | Markdown table of all `results/ml-*.json` |
| `run.sh` | The serial runs (`base`, `extra`, `hot`, `score`) |

`models/x-asr-hf/` is not in `fetch.sh`: it is the Hugging Face copy the app's catalog pins
(`csukuangfj2/sherpa-onnx-x-asr-zipformer-transducer-zh-en-punct-int8-2026-06-03` at commit
`ce812cc0`), whose encoder and decoder are a different export from the release tarball. Download
`encoder-epoch-99-avg-1.int8.onnx`, `decoder-epoch-99-avg-1.onnx`, `joiner-epoch-99-avg-1.int8.onnx`
and `tokens.txt` from that commit into it.

## Audio

| Clip | Source | Licence | Notes |
|---|---|---|---|
| `data/en_5min.wav` | NASA *Houston We Have a Podcast* ep. 403 | public domain | The mp3 now on nasa.gov (`wp-content/uploads/2025/11/ep403-positive-impacts.mp3`) no longer has the 36 s station promo, so take **0:00–5:00** (`ffmpeg -t 300 -i ep403.mp3 -ar 16000 -ac 1 -c:a pcm_s16le data/en_5min.wav`). Same speech as the 2026-12-14 cut, but Silero splits it into 23 instead of 24 segments, hence `data/segments_en_2026-12-15.json`. The reference is unchanged (`data/en_reference_5min.txt`). |
| `data/zh_meeting_5min.wav` | AISHELL-4 test meeting `S_R004S03C01` (Hugging Face `AISHELL/AISHELL-4`) | Apache-2.0 | 8-channel far-field array in a small meeting room; channel 0, 695.54–995.54 s, two speakers (supermarket and bakery planning). Reference: the TextGrid intervals inside the window, `<sil>`-style markers removed (`data/zh_meeting_reference_5min.txt`). |
| `data/zh_ascend_5min.wav` | ASCEND test split, session 3 (Hugging Face `CAiRE/ASCEND`) | CC BY-SA 4.0 | Two students in Hong Kong talking Mandarin with English mixed in (55 Mandarin, 15 English, 19 mixed utterances). The utterance files carry their start time, so `prep_zh.py` puts them back on the session timeline (23.72–323.72 s). Reference: `data/zh_ascend_reference_5min.txt` (ASCEND transcripts, CC BY-SA 4.0). |

```
bash asr-bench/multilang/fetch.sh            # models + audio (about 3.5 GB)
ffmpeg -t 300 -i asr-bench/multilang/dl/ep403.mp3 -ar 16000 -ac 1 -c:a pcm_s16le asr-bench/data/en_5min.wav
asr-bench/hotwords/.venv/Scripts/python.exe -m pip install sherpa-onnx==2.0.4 numpy psutil soundfile pyarrow opencc-python-reimplemented cn2an jiwer whisper-normalizer
asr-bench/hotwords/.venv/Scripts/python.exe asr-bench/multilang/prep_zh.py
asr-bench/hotwords/.venv/Scripts/python.exe asr-bench/common/make_segments.py data/zh_meeting_5min.wav data/segments_zh_meeting.json
asr-bench/hotwords/.venv/Scripts/python.exe asr-bench/common/make_segments.py data/zh_ascend_5min.wav data/segments_zh_ascend.json
asr-bench/hotwords/.venv/Scripts/python.exe asr-bench/common/make_segments.py data/en_5min.wav data/segments_en_2026-12-15.json
```

## Runs

```
bash asr-bench/multilang/run.sh base     # every candidate without hotwords, then scoring
bash asr-bench/multilang/run.sh extra    # original SenseVoice (2024-07-17) and the Hugging Face X-ASR files
bash asr-bench/multilang/run.sh hot      # hotwords and negative controls (transducers)
asr-bench/hotwords/.venv/Scripts/python.exe asr-bench/multilang/mem_models.py
asr-bench/hotwords/.venv/Scripts/python.exe asr-bench/multilang/summary.py
```

Do not edit `run.sh` while it runs: bash reads the script as it goes.

Three English diagnostics were run by hand with `--no-partials` (finals only, so their busy ratio
is not comparable): `en-parakeet-v3-hw-beam8` / `-beam16` (`ML_BEAM=8|16`) and
`en-parakeet-v3-hw-noshow` (the list without "Houston We Have a Podcast").

`score_cli.py` scores the app's own output (`kiku-cli transcribe --format json`, `kiku-cli realtime --out`)
with the same rules.

## Scoring

- English: `common/score_en.py` (Whisper `EnglishTextNormalizer`, WER and CER).
- Chinese: `score_zh.py` — speaker labels removed, NFKC, lower case, traditional → simplified
  (OpenCC), Arabic numbers → Chinese numerals (cn2an; the references spell numbers in characters),
  punctuation and spaces removed. Tokens are CJK characters plus whole Latin words, so on ASCEND
  this is a mixed error rate (MER); on the meeting clip it is CER.
- Hotwords: `hotword_recall.py` counts each term at most as often as the reference has it.
