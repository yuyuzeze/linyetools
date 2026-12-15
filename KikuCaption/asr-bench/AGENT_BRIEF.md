# Brief for each model-test agent

Bench root: this `asr-bench` directory (read `README.md` and `common/stream_sim.py` first — the adapter contract is in its docstring).

Machine: Windows 11 VM, AMD Ryzen 7 7700 (16 vCPU), 24 GB RAM, **no GPU**. Git Bash and PowerShell available.
Python 3.12: `py -3.12`. Use an ffmpeg that can decode mp3 (the minimal build in KikuCaption `tools/ffmpeg` cannot).

## Rules
- Work only inside `asr-bench/<your-folder>/` and write only `results/<your-name>*.json`. Do NOT modify `common/`, `data/`, other models' folders, or anything outside `asr-bench` (no KikuCaption code, no git commands, no commits).
- Create your own venv: `py -3.12 -m venv <your-folder>/.venv`; it needs `numpy psutil` plus your runtime. Use `pip install --no-cache-dir`.
- Put downloaded models in `<your-folder>/models/` and binaries in `<your-folder>/bin/` (both git-ignored). If you use huggingface_hub, set `HF_HOME=<your-folder>/models/hf-cache` so nothing lands in the global cache.
- Disk is tight (~18 GB free shared by 5 agents): stay under ~4 GB total for your folder. Delete archives after extracting.
- CPU only. Always run with `--threads 4` and configure your runtime to use 4 threads.
- Four other agents are running benchmarks at the same time, so your timing numbers will be noisy. That is OK: the coordinator will re-run every model serially afterwards for the official timings. Your job is a correct, reproducible setup plus a sanity-checked result.
- Use the model's recommended / official inference path where it is practical on Windows CPU. If the official path is impractical (e.g. Linux/GPU-only), use the closest faithful runtime (same weights) and explain why.
- The model must be loaded once in `Adapter.__init__` (no per-call process start or model reload). If you use a server process, start it in `__init__` and make sure it is killed at exit (atexit), and the simulator's memory monitor counts child processes.
- Do not use the model's own VAD; segmentation comes from `data/segments.json`. Force language = Japanese, transcription (not translation).
- Do not create `data/reference_5min.txt`.

## Steps
1. Get runtime + model, write `<your-folder>/adapter.py`.
2. Smoke test: `... stream_sim.py --adapter <your-folder>/adapter.py --out results/<name>.json --threads 4 --limit 3`; check the text is sensible Japanese.
3. Full run (no --limit), then `common/.venv/Scripts/python.exe common/score.py results/<name>.json`.
4. Sanity-check: read a few `segments_detail` finals vs `data/136_reference_full.txt` (start of the file). CER for decent models should be roughly 5–30 %. If far worse, debug (sample rate, language, decoding options, text post-processing) before reporting.
5. Write `<your-folder>/README.md`: what was installed (versions), model files + size on disk, precision/quantisation, architecture (CTC / transducer / encoder-decoder / LLM), decoding settings, the exact setup and run commands, problems met.

## Final message (keep it short)
Exact run command (from bench root), model file(s) and size, precision, runtime + version, architecture, the metrics printed by stream_sim and score.py, any quirks (hallucinations, repeats, empty outputs, punctuation present?), and anything the coordinator must know to re-run it.
