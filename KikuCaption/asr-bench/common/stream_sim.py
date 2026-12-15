"""Shared live-caption simulator. Every model uses this file unchanged.

What it simulates
-----------------
A live two-person conversation is captured from a microphone. A streaming VAD
(pre-computed once in data/segments.json, identical for all models) cuts the
speech into utterances. While an utterance is still being spoken, the app
re-recognizes the audio-so-far every PARTIAL_STEP seconds to show a "partial"
caption; when the VAD closes the utterance, the whole utterance is recognized
once more to produce the "final" caption.

There is ONE recognition worker (like a real app). Jobs are scheduled on a
virtual real-time clock:
  * a job cannot start before its audio exists (arrival time in audio seconds);
  * a job cannot start before the worker has finished the previous job;
  * final jobs are never dropped and run first, in order;
  * partial jobs are "latest wins": if the worker is busy, older partials of
    the same utterance are dropped, and partials of an utterance whose final
    has already arrived are dropped.
Each executed job is really run through the model and its wall-clock decode
time is measured, so the result equals feeding the audio in real time, without
having to wait 5 minutes per run.

Adapter contract
----------------
Write  <model_dir>/adapter.py  defining:
    class Adapter:
        name: str                         # e.g. "parakeet-tdt_ctc-0.6b-ja (sherpa-onnx int8)"
        def __init__(self, num_threads: int): ...   # load the model here
        def transcribe(self, audio) -> str: ...      # audio: float32 numpy, 16 kHz mono, [-1, 1]
        def info(self) -> dict: ...                  # runtime, precision, model files, architecture ...

Run:
    <venv python> common/stream_sim.py --adapter <model_dir>/adapter.py --out results/<name>.json [--threads 4]
Then score (common venv):
    common/.venv/Scripts/python.exe common/score.py results/<name>.json
"""
import argparse
import importlib.util
import json
import os
import pathlib
import statistics
import sys
import threading
import time
import wave

import numpy as np

ROOT = pathlib.Path(__file__).resolve().parents[1]
SR = 16000
PARTIAL_STEP = 1.0  # seconds between partial caption refreshes


def load_wav(path):
    with wave.open(str(path), "rb") as w:
        data = w.readframes(w.getnframes())
    return np.frombuffer(data, dtype=np.int16).astype(np.float32) / 32768.0


class PeakRss(threading.Thread):
    def __init__(self):
        super().__init__(daemon=True)
        import psutil
        self.proc = psutil.Process()
        self.peak = 0
        self.stop = False

    def rss_tree(self):
        total = 0
        try:
            total = self.proc.memory_info().rss
            for c in self.proc.children(recursive=True):
                try:
                    total += c.memory_info().rss
                except Exception:
                    pass
        except Exception:
            pass
        return total

    def run(self):
        while not self.stop:
            self.peak = max(self.peak, self.rss_tree())
            time.sleep(0.05)


def pct(xs, p):
    if not xs:
        return None
    xs = sorted(xs)
    k = (len(xs) - 1) * p / 100
    f = int(k)
    c = min(f + 1, len(xs) - 1)
    return round(xs[f] + (xs[c] - xs[f]) * (k - f), 3)


def summary(xs):
    if not xs:
        return None
    return {"mean": round(statistics.mean(xs), 3), "p50": pct(xs, 50),
            "p90": pct(xs, 90), "max": round(max(xs), 3)}


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("--adapter", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--no-partials", action="store_true",
                    help="only final captions (for comparison)")
    ap.add_argument("--segments", default="data/segments.json",
                    help="segments file (relative to bench root); it names the wav")
    ap.add_argument("--limit", type=int, default=0, help="debug: only first N segments")
    args = ap.parse_args()

    for k in ("OMP_NUM_THREADS", "MKL_NUM_THREADS", "OPENBLAS_NUM_THREADS"):
        os.environ.setdefault(k, str(args.threads))

    meta = json.loads((ROOT / args.segments).read_text(encoding="utf-8"))
    segs = meta["segments"][: args.limit or None]
    audio = load_wav(ROOT / meta["wav"])
    duration = segs[-1]["ready"] if args.limit else meta["duration"]

    mon = PeakRss()
    rss0 = mon.rss_tree()
    mon.start()

    spec = importlib.util.spec_from_file_location("adapter", args.adapter)
    mod = importlib.util.module_from_spec(spec)
    sys.path.insert(0, str(pathlib.Path(args.adapter).resolve().parent))
    spec.loader.exec_module(mod)

    t0 = time.perf_counter()
    model = mod.Adapter(num_threads=args.threads)
    load_time = time.perf_counter() - t0
    rss_loaded = mon.rss_tree()

    # warm-up (not counted): one short decode
    model.transcribe(audio[SR * 1: SR * 3])

    # ---- build job list -------------------------------------------------
    jobs = []  # (arrival, kind, seg_idx, audio_end_time)
    for i, s in enumerate(segs):
        if not args.no_partials:
            t = s["start"] + PARTIAL_STEP
            while t < s["ready"] - 1e-6 and t < s["end"]:
                jobs.append((round(t, 3), "partial", i, t))
                t += PARTIAL_STEP
        jobs.append((s["ready"], "final", i, s["end"]))
    jobs.sort(key=lambda j: (j[0], 0 if j[1] == "final" else 1))

    # ---- event-driven single worker ---------------------------------------
    clock = 0.0
    idx = 0
    pending_finals = []
    latest_partial = None
    final_arrived = set()
    log = []
    dropped = 0
    seg_out = [{"id": s["id"], "start": s["start"], "end": s["end"], "ready": s["ready"],
                "partials": [], "final": None} for s in segs]

    def admit(upto):
        nonlocal idx, latest_partial, dropped
        while idx < len(jobs) and jobs[idx][0] <= upto + 1e-9:
            j = jobs[idx]
            idx += 1
            if j[1] == "final":
                pending_finals.append(j)
                final_arrived.add(j[2])
                if latest_partial and latest_partial[2] == j[2]:
                    latest_partial = None
                    dropped += 1
            else:
                if latest_partial is not None:
                    dropped += 1
                latest_partial = j

    while idx < len(jobs) or pending_finals or latest_partial:
        admit(clock)
        if not pending_finals and latest_partial is None:
            clock = max(clock, jobs[idx][0])
            continue
        if pending_finals:
            job = pending_finals.pop(0)
        else:
            job = latest_partial
            latest_partial = None
            if job[2] in final_arrived:
                dropped += 1
                continue
        arrival, kind, si, aend = job
        s = segs[si]
        a = audio[int(s["start"] * SR): int(aend * SR)]
        start = max(clock, arrival)
        t1 = time.perf_counter()
        text = model.transcribe(a)
        dt = time.perf_counter() - t1
        done = start + dt
        clock = done
        rec = {"kind": kind, "seg": si, "arrival": arrival, "start": round(start, 3),
               "done": round(done, 3), "decode": round(dt, 4),
               "audio_sec": round(len(a) / SR, 3), "text": text}
        log.append(rec)
        if kind == "final":
            seg_out[si]["final"] = {"text": text, "done": round(done, 3), "decode": round(dt, 4),
                                    "latency_from_speech_end": round(done - s["end"], 3)}
        else:
            seg_out[si]["partials"].append({"audio_upto": round(aend, 3), "done": round(done, 3),
                                            "text": text})
        if len(log) % 10 == 0:
            print(f"  [{kind:7}] seg {si:3d} clock {clock:7.1f}s  decode {dt:6.3f}s  {text[:40]!r}",
                  flush=True)

    mon.stop = True
    mon.join()

    finals = [r for r in log if r["kind"] == "final"]
    partials = [r for r in log if r["kind"] == "partial"]
    final_lat = [o["final"]["latency_from_speech_end"] for o in seg_out]
    # time from speech start until the first caption text (partial or final) appears
    first_text = []
    partial_lag = []
    for o in seg_out:
        times = [p["done"] for p in o["partials"] if p["text"].strip()]
        if o["final"]["text"].strip():
            times.append(o["final"]["done"])
        if times:
            first_text.append(min(times) - o["start"])
        for p in o["partials"]:
            partial_lag.append(p["done"] - p["audio_upto"])
    final_compute = sum(r["decode"] for r in finals)
    total_compute = sum(r["decode"] for r in log)
    speech = sum(s["end"] - s["start"] for s in segs)

    result = {
        "model": model.name,
        "segments_file": args.segments,
        "info": model.info(),
        "threads": args.threads,
        "partials_enabled": not args.no_partials,
        "partial_step_sec": PARTIAL_STEP,
        "audio_duration_sec": duration,
        "speech_sec": round(speech, 3),
        "segments": len(segs),
        "load_time_sec": round(load_time, 2),
        "rss_after_load_mb": round((rss_loaded - rss0) / 2**20, 1),
        "peak_rss_mb": round(mon.peak / 2**20, 1),
        "rtf_final_only": round(final_compute / speech, 4),
        "busy_ratio": round(total_compute / duration, 4),
        "final_decode_sec": summary([r["decode"] for r in finals]),
        "final_latency_from_speech_end_sec": summary(final_lat),
        "time_to_first_caption_sec": summary(first_text),
        "partial_display_lag_sec": summary(partial_lag),
        "partials_run": len(partials),
        "partials_dropped": dropped,
        "processing_finished_at_sec": round(clock, 2),
        "hypothesis": "".join(o["final"]["text"] for o in seg_out),
        "segments_detail": seg_out,
    }
    out = pathlib.Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(result, ensure_ascii=False, indent=1), encoding="utf-8")
    keys = ["model", "load_time_sec", "peak_rss_mb", "rtf_final_only", "busy_ratio",
            "final_latency_from_speech_end_sec", "time_to_first_caption_sec",
            "partial_display_lag_sec", "partials_run", "partials_dropped"]
    print(json.dumps({k: result[k] for k in keys}, ensure_ascii=False, indent=1))


if __name__ == "__main__":
    main()
