"""Score an English result file: WER (primary) and CER, using Whisper's
EnglishTextNormalizer on both sides (standard Open ASR Leaderboard practice:
lower-case, punctuation removed, numbers/spelling normalised).

Reference: data/en_reference_5min.txt if it exists (fixed, same for all models),
otherwise the prefix of data/en_reference_full.txt that best matches ("auto").

Usage: common/.venv/Scripts/python.exe common/score_en.py results/en-<name>.json [...]
"""
import json
import pathlib
import sys

import jiwer
from whisper_normalizer.english import EnglishTextNormalizer

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from score import prefix_costs, strip_labels  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parents[1]
NORM = EnglishTextNormalizer()


def norm_words(text):
    return NORM(text.replace("’", "'").replace("…", " ")).split()


def reference_for(hyp_w):
    fixed = ROOT / "data" / "en_reference_5min.txt"
    if fixed.exists():
        return norm_words(strip_labels(fixed.read_text(encoding="utf-8"))), "fixed"
    full = norm_words(strip_labels((ROOT / "data" / "en_reference_full.txt").read_text(encoding="utf-8")))
    window = full[: int(len(hyp_w) * 1.5) + 50]
    costs = prefix_costs(hyp_w, window)
    lo = int(len(hyp_w) * 0.6)
    best = min(range(lo, len(costs)), key=lambda L: costs[L])
    return full[:best], "auto"


def score(path):
    res = json.loads(pathlib.Path(path).read_text(encoding="utf-8"))
    hyp = norm_words(res["hypothesis"] if "hypothesis" in res else "")
    # finals are concatenated without separators; rebuild with spaces for English
    hyp = norm_words(" ".join(o["final"]["text"] for o in res["segments_detail"]))
    ref, mode = reference_for(hyp)
    r, h = " ".join(ref), " ".join(hyp)
    m = jiwer.process_words(r, h)
    cer = jiwer.cer(r, h)
    out = {"wer": round(m.wer, 4), "sub": m.substitutions, "del": m.deletions, "ins": m.insertions,
           "ref_words": len(ref), "hyp_words": len(hyp), "cer": round(cer, 4), "reference": mode}
    res["score"] = out
    pathlib.Path(path).write_text(json.dumps(res, ensure_ascii=False, indent=1), encoding="utf-8")
    print(f"{res['model']}: WER {m.wer:.2%} (S{m.substitutions} D{m.deletions} I{m.insertions}, "
          f"ref {len(ref)} words, {mode})  CER {cer:.2%}")
    return out


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    for p in sys.argv[1:]:
        score(p)
