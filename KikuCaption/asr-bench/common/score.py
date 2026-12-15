"""Score a result file against the reference script.

CER  = character error rate after normalisation (NFKC, strip speaker labels,
       punctuation, symbols, whitespace).
CER-kana = the same after converting both sides to hiragana (pykakasi), so
       kanji/kana spelling differences ("聞く"/"きく") are not counted as errors.

Reference cut: the reference covers the whole episode. If data/reference_5min.txt
exists it is used (fixed, identical for all models). Otherwise the reference
prefix that best matches the hypothesis is used (marked "auto").

Usage: common/.venv/Scripts/python.exe common/score.py results/<name>.json [...]
"""
import json
import pathlib
import re
import sys
import unicodedata

ROOT = pathlib.Path(__file__).resolve().parents[1]


def strip_labels(text):
    return "\n".join(re.sub(r"^[^:：\n]{1,12}[:：]\s*", "", ln) for ln in text.splitlines())


def norm(text):
    text = unicodedata.normalize("NFKC", text).lower()
    return "".join(ch for ch in text
                   if not unicodedata.category(ch)[0] in "PSZC")


_kks = None


def to_kana(text):
    global _kks
    if _kks is None:
        import pykakasi
        _kks = pykakasi.kakasi()
    return "".join(item["hira"] for item in _kks.convert(text))


def edit_ops(h, r):
    """Levenshtein with S/D/I counts."""
    n, m = len(h), len(r)
    prev = [(j, 0, j, 0) for j in range(m + 1)]  # (cost, S, D, I) ; D = ref char missing
    for i in range(1, n + 1):
        cur = [(i, 0, 0, i)] + [None] * m
        hi = h[i - 1]
        for j in range(1, m + 1):
            a = prev[j - 1]
            sub = (a[0] + (hi != r[j - 1]), a[1] + (hi != r[j - 1]), a[2], a[3])
            b = cur[j - 1]
            dele = (b[0] + 1, b[1], b[2] + 1, b[3])
            c = prev[j]
            ins = (c[0] + 1, c[1], c[2], c[3] + 1)
            cur[j] = min(sub, dele, ins)
        prev = cur
    return prev[m]


def prefix_costs(h, r):
    """Edit distance of h against every prefix of r (last DP row)."""
    prev = list(range(len(r) + 1))
    for i in range(1, len(h) + 1):
        cur = [0] * (len(r) + 1)
        hi = h[i - 1]
        for j in range(len(r) + 1):
            if j == 0:
                cur[0] = i
                continue
            cur[j] = min(prev[j - 1] + (hi != r[j - 1]), cur[j - 1] + 1, prev[j] + 1)
        prev = cur
    return prev


def reference_for(hyp_n):
    fixed = ROOT / "data" / "reference_5min.txt"
    if fixed.exists():
        return norm(strip_labels(fixed.read_text(encoding="utf-8"))), "fixed"
    full = norm(strip_labels((ROOT / "data" / "136_reference_full.txt").read_text(encoding="utf-8")))
    window = full[: int(len(hyp_n) * 1.5) + 200]
    costs = prefix_costs(hyp_n, window)
    lo = int(len(hyp_n) * 0.6)
    best = min(range(lo, len(costs)), key=lambda L: costs[L])
    return full[:best], "auto"


def score(path):
    res = json.loads(pathlib.Path(path).read_text(encoding="utf-8"))
    hyp = norm(res["hypothesis"])
    ref, mode = reference_for(hyp)
    c, s, d, i = edit_ops(hyp, ref)
    cer = c / max(1, len(ref))
    hk, rk = norm(to_kana(hyp)), norm(to_kana(ref))
    ck = edit_ops(hk, rk)[0] / max(1, len(rk))
    out = {"cer": round(cer, 4), "sub": s, "del": d, "ins": i,
           "ref_chars": len(ref), "hyp_chars": len(hyp),
           "cer_kana": round(ck, 4), "reference": mode}
    res["score"] = out
    pathlib.Path(path).write_text(json.dumps(res, ensure_ascii=False, indent=1), encoding="utf-8")
    print(f"{res['model']}: CER {cer:.2%} (S{s} D{d} I{i}, ref {len(ref)} chars, {mode})  "
          f"CER-kana {ck:.2%}")
    return out


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    for p in sys.argv[1:]:
        score(p)
