"""CER and hotword counts using the same normalisation as asr-bench/common/score.py."""
import importlib.util
import pathlib
import unicodedata

_SCORE = pathlib.Path(__file__).resolve().parents[1] / "common" / "score.py"
_spec = importlib.util.spec_from_file_location("bench_score", _SCORE)
_mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_mod)

norm = _mod.norm
strip_labels = _mod.strip_labels
edit_ops = _mod.edit_ops


def read_hotwords(path):
    words = []
    for line in pathlib.Path(path).read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        words.append(line)
    return words


def count_occ(text_n, word):
    w = norm(word)
    if not w:
        return 0
    n = 0
    i = 0
    while True:
        j = text_n.find(w, i)
        if j < 0:
            return n
        n += 1
        i = j + len(w)


def cer_of(hyp, ref):
    h = norm(strip_labels(hyp))
    r = norm(strip_labels(ref))
    c, s, d, i = edit_ops(h, r)
    return {
        "cer": c / max(1, len(r)),
        "sub": s,
        "del": d,
        "ins": i,
        "ref_chars": len(r),
        "hyp_chars": len(h),
    }


def hotword_stats(hyp, ref, words):
    # Same speaker-label stripping as CER, so "今井智章:" in the script
    # is not counted as a spoken occurrence.
    h = norm(strip_labels(hyp))
    r = norm(strip_labels(ref))
    rows = []
    ref_total = hyp_hit = false_ins = 0
    for w in words:
        rc, hc = count_occ(r, w), count_occ(h, w)
        ref_total += rc
        hyp_hit += min(hc, rc)
        false_ins += max(0, hc - rc)
        rows.append({"word": w, "ref": rc, "hyp": hc})
    recall = None if ref_total == 0 else hyp_hit / ref_total
    return {
        "recall": recall,
        "ref_occurrences": ref_total,
        "matched": hyp_hit,
        "false_insertions": false_ins,
        "per_word": rows,
    }


def nfkc(text):
    return unicodedata.normalize("NFKC", text)
