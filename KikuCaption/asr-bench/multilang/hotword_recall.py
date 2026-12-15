"""Hotword recall / false insertions of result files against their reference.

Both sides: speaker labels removed, NFKC, lower case, traditional -> simplified, punctuation /
symbols / whitespace removed (so "Dana Farber" matches "dana-farber"). A term counts at most as
often as the reference says it; occurrences beyond that are false insertions.

Usage: <venv python> multilang/hotword_recall.py <hotwords.txt> results/ml-*.json
"""
import json
import pathlib
import re
import sys
import unicodedata

import opencc

ROOT = pathlib.Path(__file__).resolve().parents[1]

T2S = opencc.OpenCC("t2s")
REFS = {
    "data/segments_zh_meeting.json": "data/zh_meeting_reference_5min.txt",
    "data/segments_zh_ascend.json": "data/zh_ascend_reference_5min.txt",
    "data/segments_en_2026-12-15.json": "data/en_reference_5min.txt",
}


def strip_labels(text):
    """`Name:` speaker labels up to 24 characters (`common/score.py` stops at 12, which keeps
    "Chris Williams:" in the English reference)."""
    return "\n".join(re.sub(r"^[^:：\n]{1,24}[:：]\s*", "", ln) for ln in text.splitlines())


def norm(text):
    text = T2S.convert(unicodedata.normalize("NFKC", text).lower())
    return "".join(ch for ch in text if unicodedata.category(ch)[0] not in "PSZC")


def count(text, word):
    n = i = 0
    while (j := text.find(word, i)) >= 0:
        n, i = n + 1, j + len(word)
    return n


def terms(path):
    out = []
    for line in pathlib.Path(path).read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            out.append(line.rsplit(" :", 1)[0])
    return out


def stats(result, words):
    res = json.loads(pathlib.Path(result).read_text(encoding="utf-8"))
    ref = norm(strip_labels((ROOT / REFS[res["segments_file"]]).read_text(encoding="utf-8")))
    hyp = norm(" ".join(o["final"]["text"] for o in res["segments_detail"]))
    total = hit = extra = 0
    rows = []
    for w in words:
        rc, hc = count(ref, norm(w)), count(hyp, norm(w))
        total, hit, extra = total + rc, hit + min(rc, hc), extra + max(0, hc - rc)
        rows.append({"word": w, "ref": rc, "hyp": hc})
    out = {"matched": hit, "ref_occurrences": total, "false_insertions": extra, "per_word": rows}
    res.setdefault("hotword_stats", {})[pathlib.Path(sys.argv[1]).name] = out
    pathlib.Path(result).write_text(json.dumps(res, ensure_ascii=False, indent=1), encoding="utf-8")
    print(f"{res['model']}: recall {hit}/{total}, false insertions {extra}")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ws = terms(sys.argv[1])
    for p in sys.argv[2:]:
        stats(p, ws)
