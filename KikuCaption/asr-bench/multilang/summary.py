"""Prints the multilang result table (markdown) from results/ml-*.json after scoring.

Usage: <venv python> multilang/summary.py
"""
import glob
import json
import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]


def row(path):
    r = json.loads(pathlib.Path(path).read_text(encoding="utf-8"))
    s = r.get("score") or {}
    err = s.get("wer", s.get("cer"))
    hs = r.get("hotword_stats") or {}
    hot = ", ".join(f"{k.replace('hotwords_', '').replace('.txt', '')} {v['matched']}/{v['ref_occurrences']}"
                    f"{'' if not v['false_insertions'] else ' +' + str(v['false_insertions'])}" for k, v in hs.items())
    info = r["info"]
    lat = r["final_latency_from_speech_end_sec"]
    return {
        "run": pathlib.Path(path).stem.removeprefix("ml-"),
        "error": "" if err is None else f"{err:.2%}",
        "cer": "" if "wer" not in s else f"{s['cer']:.2%}",
        "rtf": r["rtf_final_only"],
        "busy": r["busy_ratio"],
        "final_p50_p90": f"{lat['p50']:.2f} / {lat['p90']:.2f}",
        "rss_mb": r["peak_rss_mb"],
        "size_mb": info.get("model_size_mb"),
        "load_s": r["load_time_sec"],
        "decoding": info.get("decoding"),
        "hotwords": hot,
    }


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    paths = sorted(p for p in glob.glob(str(ROOT / "results" / "ml-*.json")) if not p.endswith("ml-memory.json"))
    rows = [row(p) for p in paths]
    keys = list(rows[0].keys())
    print("| " + " | ".join(keys) + " |")
    print("|" + "---|" * len(keys))
    for r in rows:
        print("| " + " | ".join(str(r[k]) for k in keys) + " |")


if __name__ == "__main__":
    main()
