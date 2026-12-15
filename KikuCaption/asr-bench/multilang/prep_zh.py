"""Builds the two Chinese test clips and their references from the files fetch.sh downloaded.

meeting  AISHELL-4 test meeting S_R004S03C01 (Apache-2.0): 5 speakers in a small room, recorded by
         an 8-channel far-field array. Channel 0, the 300 s window with the most speech and the
         least overlap whose two ends fall into silence and in which at least two people talk.
         Reference = every annotated interval inside the window, in start order, markers such as
         <sil> / <%> removed.
ascend   ASCEND test split (CC BY-SA 4.0): two speakers in Hong Kong, conversational Mandarin with
         English mixed in. The 300 s window (same rule) of the session with the largest share of
         Mandarin-only speech; the utterances are put back at their original times.

Writes data/zh_meeting_5min.wav, data/zh_meeting_reference_5min.txt, data/zh_ascend_5min.wav,
data/zh_ascend_reference_5min.txt (wav files are not committed).

Usage: <venv python> multilang/prep_zh.py
"""
import io
import json
import pathlib
import re
import sys
import wave

import numpy as np
import pyarrow.parquet as pq
import soundfile as sf

ROOT = pathlib.Path(__file__).resolve().parents[1]
DL = ROOT / "multilang" / "dl"
DATA = ROOT / "data"
SR = 16000
WINDOW = 300.0


def write_wav(path, audio):
    pcm = np.clip(np.round(audio * 32768.0), -32768, 32767).astype("<i2")
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(SR)
        w.writeframes(pcm.tobytes())


def textgrid_intervals(path):
    """(start, end, speaker, text) for every non-empty interval of every tier."""
    tier = None
    out = []
    xmin = xmax = None
    for line in path.read_text(encoding="utf-8").splitlines():
        s = line.strip()
        if s.startswith("name ="):
            tier = s.split("=", 1)[1].strip().strip('"')
        elif s.startswith("xmin ="):
            xmin = float(s.split("=", 1)[1])
        elif s.startswith("xmax ="):
            xmax = float(s.split("=", 1)[1])
        elif s.startswith("text =") and tier is not None:
            text = s.split("=", 1)[1].strip().strip('"')
            text = re.sub(r"<[^>]*>", "", text).strip()
            if text:
                out.append((xmin, xmax, tier, text))
    return sorted(out)


def best_window(iv, total, min_each=20.0):
    """Start of the 300 s window with most speech minus 3x overlap, both ends in silence and at
    least two speakers with `min_each` seconds of speech each."""
    def busy(t):
        return any(a < t < b for a, b, _, _ in iv)

    def two_speakers(lo, hi):
        per = {}
        for a, b, spk, _ in iv:
            if a >= lo and b <= hi:
                per[spk] = per.get(spk, 0.0) + b - a
        return sum(1 for v in per.values() if v >= min_each) >= 2

    def covered(lo, hi):
        marks = sorted({lo, hi, *[x for a, b, _, _ in iv for x in (a, b) if lo < x < hi]})
        speech = overlap = 0.0
        for a, b in zip(marks, marks[1:]):
            mid = (a + b) / 2
            n = sum(1 for s, e, _, _ in iv if s <= mid < e)
            speech += (b - a) * (n > 0)
            overlap += (b - a) * (n > 1)
        return speech, overlap

    best = None
    for start in sorted({b for _, b, _, _ in iv} | {0.0}):
        end = start + WINDOW
        if end > total or busy(start) or busy(end) or not two_speakers(start, end):
            continue
        speech, overlap = covered(start, end)
        key = speech - 3 * overlap
        if best is None or key > best[0]:
            best = (key, start, speech, overlap)
    return best


def meeting():
    audio, sr = sf.read(DL / "S_R004S03C01.flac", dtype="float32", always_2d=True)
    assert sr == SR
    ch0 = audio[:, 0]
    iv = textgrid_intervals(DL / "S_R004S03C01.TextGrid")
    _, start, speech, overlap = best_window(iv, len(ch0) / SR)
    inside = [x for x in iv if x[0] >= start and x[1] <= start + WINDOW]
    clip = ch0[int(start * SR): int((start + WINDOW) * SR)]
    write_wav(DATA / "zh_meeting_5min.wav", clip)
    ref = "\n".join(f"{spk}: {text}" for _, _, spk, text in inside)
    (DATA / "zh_meeting_reference_5min.txt").write_text(ref + "\n", encoding="utf-8")
    speakers = sorted({spk for _, _, spk, _ in inside})
    print(f"meeting: window {start:.2f}-{start + WINDOW:.2f}s, speech {speech:.1f}s, overlap {overlap:.1f}s, "
          f"{len(inside)} intervals, speakers {speakers}")
    return {"source": "AISHELL-4 test S_R004S03C01.flac, channel 0", "start_sec": round(start, 3),
            "duration_sec": WINDOW, "speech_sec": round(speech, 1), "overlap_sec": round(overlap, 1),
            "intervals": len(inside), "speakers": speakers}


def ascend():
    """Each utterance file is named ses<S>_spk<K>_L<n>_<start>_<duration>.wav: the utterances are
    put back at their original times, so the clip is the session's dialogue (unannotated audio
    between utterances is silence)."""
    rows = pq.read_table(DL / "ascend_test.parquet").to_pylist()
    for r in rows:
        m = re.search(r"_(\d+(?:\.\d+)?)_(\d+(?:\.\d+)?)\.wav$", r["path"])
        r["t0"], r["t1"] = float(m.group(1)), float(m.group(1)) + float(m.group(2))
    by_session = {}
    for r in rows:
        by_session.setdefault(r["session_id"], []).append(r)

    def as_iv(rs):
        return sorted((r["t0"], r["t1"], r["original_speaker_id"], r["transcription"]) for r in rs)

    best = None
    for session, rs in by_session.items():
        iv = as_iv(rs)
        w = best_window(iv, max(b for _, b, _, _ in iv) + 1.0, min_each=30.0)
        if w is None:
            continue
        start = w[1]
        inside = [r for r in rs if r["t0"] >= start and r["t1"] <= start + WINDOW]
        zh = sum(r["t1"] - r["t0"] for r in inside if r["language"] == "zh") / sum(r["t1"] - r["t0"] for r in inside)
        if best is None or zh > best[0]:
            best = (zh, session, start, inside)
    zh, session, start, inside = best
    inside.sort(key=lambda r: r["t0"])
    clip = np.zeros(int(WINDOW * SR), dtype=np.float32)
    for r in inside:
        a, sr = sf.read(io.BytesIO(r["audio"]["bytes"]), dtype="float32", always_2d=True)
        assert sr == SR
        at = int((r["t0"] - start) * SR)
        a = a[: len(clip) - at, 0]
        clip[at: at + len(a)] += a
    write_wav(DATA / "zh_ascend_5min.wav", np.clip(clip, -1.0, 1.0))
    ref = [f"S{r['original_speaker_id']}: {r['transcription']}" for r in inside]
    (DATA / "zh_ascend_reference_5min.txt").write_text("\n".join(ref) + "\n", encoding="utf-8")
    langs = {k: sum(1 for r in inside if r["language"] == k) for k in ("zh", "en", "mixed")}
    speakers = sorted({r["original_speaker_id"] for r in inside})
    print(f"ascend: session {session}, window {start:.2f}s, {len(ref)} utterances, Mandarin-only share {zh:.0%}, "
          f"languages {langs}, speakers {speakers}")
    return {"source": f"ASCEND test, session {session}", "start_sec": round(start, 3), "duration_sec": WINDOW,
            "utterances": len(ref), "languages": langs, "speakers": speakers, "topic": inside[0]["topic"]}


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    info = {"meeting": meeting(), "ascend": ascend()}
    (ROOT / "multilang" / "clips.json").write_text(json.dumps(info, ensure_ascii=False, indent=1), encoding="utf-8")


if __name__ == "__main__":
    main()
