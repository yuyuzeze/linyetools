"""Scores app output: a `kiku-cli transcribe --format json` file (a list of captions) or a
`kiku-cli realtime --out` report (`hypothesis`), with the same normalisation as the bench.

Usage: <venv python> multilang/score_cli.py <ja|en|zh-meeting|zh-ascend> <file.json> [hotwords.txt]
"""
import json
import pathlib
import sys

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(ROOT / "common"))
sys.path.insert(0, str(HERE))

from score import edit_ops, norm, strip_labels  # noqa: E402

REFS = {
    "ja": "data/reference_5min.txt",
    "en": "data/en_reference_5min.txt",
    "zh-meeting": "data/zh_meeting_reference_5min.txt",
    "zh-ascend": "data/zh_ascend_reference_5min.txt",
}


def hypothesis(path, lang):
    data = json.loads(pathlib.Path(path).read_text(encoding="utf-8-sig"))
    if isinstance(data, list):
        texts = [c["text"] for c in data]
        return (" " if lang == "en" else "").join(texts)
    return data["hypothesis"]


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    lang, path = sys.argv[1], sys.argv[2]
    hyp = hypothesis(path, lang)
    ref_text = (ROOT / REFS[lang]).read_text(encoding="utf-8")
    out = {"language": lang, "file": pathlib.Path(path).name}
    if lang == "ja":
        h, r = norm(hyp), norm(strip_labels(ref_text))
        c, s, d, i = edit_ops(h, r)
        out.update(cer=round(c / len(r), 4), sub=s, dele=d, ins=i, ref=len(r))
    elif lang == "en":
        import jiwer
        from score_en import norm_words
        h, r = " ".join(norm_words(hyp)), " ".join(norm_words(strip_labels(ref_text)))
        m = jiwer.process_words(r, h)
        out.update(wer=round(m.wer, 4), sub=m.substitutions, dele=m.deletions, ins=m.insertions,
                   ref=len(r.split()), cer=round(jiwer.cer(r, h), 4))
    else:
        from score_zh import tokens
        h, r = tokens(hyp), tokens(ref_text)
        c, s, d, i = edit_ops(h, r)
        out.update(cer=round(c / len(r), 4), sub=s, dele=d, ins=i, ref=len(r))
    if len(sys.argv) > 3:
        from hotword_recall import count, norm as hnorm, strip_labels as strip_long_labels, terms
        hr, hh = hnorm(strip_long_labels(ref_text)), hnorm(hyp)
        total = hit = extra = 0
        for w in terms(sys.argv[3]):
            rc, hc = count(hr, hnorm(w)), count(hh, hnorm(w))
            total, hit, extra = total + rc, hit + min(rc, hc), extra + max(0, hc - rc)
        out["hotwords"] = f"{hit}/{total}, false insertions {extra}"
    print(json.dumps(out, ensure_ascii=False))


if __name__ == "__main__":
    main()
