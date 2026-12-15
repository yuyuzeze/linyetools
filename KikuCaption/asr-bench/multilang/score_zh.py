"""Score a Chinese result file.

Both sides: speaker labels removed, NFKC, lower case, traditional -> simplified (OpenCC t2s),
Arabic numbers -> Chinese numerals (cn2an, the references write numbers in characters), then
punctuation, symbols and whitespace removed. Tokens are single CJK characters and whole Latin /
digit words, so on code-switched speech this is the mixed error rate (MER); on Mandarin-only
speech it equals CER.

The reference is chosen by the result's segments file:
  data/segments_zh_meeting.json -> data/zh_meeting_reference_5min.txt
  data/segments_zh_ascend.json  -> data/zh_ascend_reference_5min.txt

Usage: <venv python> multilang/score_zh.py results/ml-*.json
"""
import json
import pathlib
import re
import sys
import unicodedata

import cn2an
import opencc

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "common"))
from score import edit_ops, strip_labels  # noqa: E402

T2S = opencc.OpenCC("t2s")
REFS = {
    "data/segments_zh_meeting.json": "data/zh_meeting_reference_5min.txt",
    "data/segments_zh_ascend.json": "data/zh_ascend_reference_5min.txt",
}


def numerals(text):
    def conv(m):
        s = m.group(0)
        try:
            return cn2an.an2cn(s, "low")
        except Exception:
            return s
    return re.sub(r"\d+(?:\.\d+)?", conv, text)


def tokens(text):
    text = unicodedata.normalize("NFKC", strip_labels(text)).lower()
    text = numerals(T2S.convert(text))
    text = "".join(" " if unicodedata.category(ch)[0] in "PSZC" else ch for ch in text)
    out = []
    for word in text.split():
        buf = ""
        for ch in word:
            if "\u3400" <= ch <= "\u9fff" or "\uf900" <= ch <= "\ufaff":
                if buf:
                    out.append(buf)
                    buf = ""
                out.append(ch)
            else:
                buf += ch
        if buf:
            out.append(buf)
    return out


def score(path):
    res = json.loads(pathlib.Path(path).read_text(encoding="utf-8"))
    ref_file = REFS[res["segments_file"]]
    ref = tokens((ROOT / ref_file).read_text(encoding="utf-8"))
    hyp = tokens(" ".join(o["final"]["text"] for o in res["segments_detail"]))
    c, s, d, i = edit_ops(hyp, ref)
    err = c / max(1, len(ref))
    out = {"cer": round(err, 4), "sub": s, "del": d, "ins": i, "ref_tokens": len(ref), "hyp_tokens": len(hyp),
           "reference": ref_file}
    res["score"] = out
    pathlib.Path(path).write_text(json.dumps(res, ensure_ascii=False, indent=1), encoding="utf-8")
    print(f"{res['model']} [{pathlib.Path(ref_file).stem}]: CER/MER {err:.2%} (S{s} D{d} I{i}, ref {len(ref)})")
    return out


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    for p in sys.argv[1:]:
        score(p)
