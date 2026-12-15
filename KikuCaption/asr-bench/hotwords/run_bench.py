"""Hotword benchmark for parakeet-tdt_ctc-0.6b-ja on CPU.

Usage (from asr-bench/hotwords, venv python):
  python probe_sherpa.py
  python run_bench.py --calibrate
  python run_bench.py
"""
import argparse
import gc
import json
import os
import pathlib
import sys
import time
import wave

import numpy as np
import onnxruntime as ort
import psutil

import ctc_decode
import scoring
import tdt_decode

HERE = pathlib.Path(__file__).resolve().parent
BENCH = HERE.parent
CTC_DIR = pathlib.Path(os.environ.get(
    "KIKU_CTC_MODEL",
    r"C:\Users\yuyuzeze\Desktop\testdata\kiku-models\sherpa\parakeet-tdt_ctc-0.6b-ja-int8"))
TDT_DIR = pathlib.Path(os.environ.get(
    "KIKU_TDT_MODEL",
    r"C:\Users\yuyuzeze\Desktop\testdata\kiku-models\onnx-asr-tdt-int8"))
WAV = pathlib.Path(os.environ.get(
    "KIKU_WAV_5MIN",
    r"C:\Users\yuyuzeze\Desktop\testdata\kiku-models\136_5min.wav"))
MEETING = pathlib.Path(os.environ.get(
    "KIKU_WAV_MEETING",
    r"C:\Users\yuyuzeze\Desktop\testdata\kiku-models\2026-11-05 10-37-14.wav"))
SEGMENTS = BENCH / "data" / "segments.json"
REF = (BENCH / "data" / "reference_5min.txt").read_text(encoding="utf-8")
THREADS = 4
SR = 16000

PROC = psutil.Process(os.getpid())


def rss_mb():
    return PROC.memory_info().rss / 2**20


def file_mb(paths):
    return round(sum(pathlib.Path(p).stat().st_size for p in paths) / 2**20, 1)


def read_span(path, start, end):
    with wave.open(str(path), "rb") as w:
        if w.getframerate() != SR or w.getnchannels() != 1 or w.getsampwidth() != 2:
            raise RuntimeError(f"expected 16 kHz mono s16, got {path}")
        a = max(0, int(start * SR))
        b = min(w.getnframes(), int(end * SR))
        w.setpos(a)
        frames = w.readframes(b - a)
    return np.frombuffer(frames, dtype=np.int16).astype(np.float32) / 32768.0


def session_options():
    so = ort.SessionOptions()
    so.intra_op_num_threads = THREADS
    so.inter_op_num_threads = 1
    so.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    return so


def asr_options():
    return {"sess_options": session_options(), "providers": ["CPUExecutionProvider"]}


def nemo80():
    from onnx_asr.preprocessors.preprocessor import OnnxPreprocessor
    return OnnxPreprocessor("nemo80", asr_options())


def ctc_logprobs(sess, pre, audio):
    wave_b = np.ascontiguousarray(audio, dtype=np.float32)[None, :]
    lengths = np.array([audio.shape[0]], dtype=np.int64)
    feats, feat_lens = pre(wave_b, lengths)
    logp = sess.run(["logprobs"], {"audio_signal": feats, "length": feat_lens})[0]
    return np.asarray(logp[0], dtype=np.float32)


def load_tdt():
    import onnx_asr
    # load_model returns a text adapter. The NeMo module is adapter.asr.
    return onnx_asr.load_model(None, path=str(TDT_DIR), quantization="int8", **asr_options())


def encode_tdt(model, audio):
    wave_b = np.ascontiguousarray(audio, dtype=np.float32)[None, :]
    lengths = np.array([audio.shape[0]], dtype=np.int64)
    feats, feat_lens = model._preprocessor(wave_b, lengths)
    enc, enc_lens = model._encode(feats, feat_lens)
    n = int(enc_lens[0])
    if model.clamp_encoder_out_lens:
        n = min(n, enc.shape[1])
    return enc[0], n


def pieces_of(path):
    return ctc_decode.load_pieces(path)


def phrase_seqs(phrases, pieces):
    seqs, report = ctc_decode.encode_phrases(phrases, pieces)
    return seqs, report


def row_metrics(name, hyp, ref, words, seconds, speech_sec, size_mb, peak, extra=None):
    cer = scoring.cer_of(hyp, ref)
    hw = scoring.hotword_stats(hyp, ref, words)
    out = {
        "name": name,
        "cer": round(cer["cer"], 4),
        "sub": cer["sub"],
        "del": cer["del"],
        "ins": cer["ins"],
        "ref_chars": cer["ref_chars"],
        "hotword_recall": None if hw["recall"] is None else round(hw["recall"], 4),
        "hotword_matched": hw["matched"],
        "hotword_ref_occurrences": hw["ref_occurrences"],
        "false_insertions": hw["false_insertions"],
        "per_word": hw["per_word"],
        "rtf": None if speech_sec <= 0 else round(seconds / speech_sec, 4),
        "seconds": round(seconds, 2),
        "speech_sec": round(speech_sec, 2),
        "model_size_mb": size_mb,
        "peak_rss_mb": round(peak, 1),
        "hypothesis": hyp,
    }
    if extra:
        out.update(extra)
    recall = "n/a" if out["hotword_recall"] is None else f"{out['hotword_recall']:.1%}"
    print(f"{name}: CER {out['cer']:.2%}  recall {recall}  "
          f"false+ {out['false_insertions']}  RTF {out['rtf']}  "
          f"RSS {out['peak_rss_mb']} MB", flush=True)
    return out


def sherpa_greedy(segments, wav_path):
    import sherpa_onnx
    t0 = time.perf_counter()
    rec = sherpa_onnx.OfflineRecognizer.from_nemo_ctc(
        model=str(CTC_DIR / "model.int8.onnx"),
        tokens=str(CTC_DIR / "tokens.txt"),
        num_threads=THREADS, sample_rate=SR, feature_dim=80,
        decoding_method="greedy_search", provider="cpu")
    load = time.perf_counter() - t0
    texts = []
    speech = 0.0
    peak = rss_mb()
    t1 = time.perf_counter()
    for seg in segments:
        audio = read_span(wav_path, seg["start"], seg["end"])
        speech += len(audio) / SR
        s = rec.create_stream()
        s.accept_waveform(SR, audio)
        rec.decode_stream(s)
        texts.append(s.result.text.strip())
        peak = max(peak, rss_mb())
    decode = time.perf_counter() - t1
    return "".join(texts), decode, speech, peak, load


def decode_cached(logps, pieces, blank, seqs, kind, score, beam, topk):
    t0 = time.perf_counter()
    parts = []
    for lp in logps:
        if kind == "greedy":
            ids = ctc_decode.greedy(lp, blank)
        else:
            ids = ctc_decode.prefix_beam(lp, blank, beam, topk, seqs, score)
        parts.append(ctc_decode.ids_to_text(ids, pieces))
    return "".join(parts), time.perf_counter() - t0


def pyctc_decode(logps, pieces, hotwords, weight, beam_width):
    from pyctcdecode import build_ctcdecoder
    labels = ["" if p == "<blk>" else p for p in pieces]
    dec = build_ctcdecoder(labels)
    t0 = time.perf_counter()
    parts = []
    kwargs = {"beam_width": beam_width}
    if hotwords:
        kwargs["hotwords"] = hotwords
        kwargs["hotword_weight"] = weight
    for lp in logps:
        parts.append(dec.decode(lp, **kwargs).strip())
    return "".join(parts), time.perf_counter() - t0


def tdt_texts(model, encoded, pieces, seqs, mode, score, beam):
    t0 = time.perf_counter()
    parts = []
    for frames, n in encoded:
        if mode == "greedy":
            parts.append(tdt_decode.greedy(
                model, frames, n, pieces, seqs, score))
        else:
            parts.append(tdt_decode.modified_beam(
                model, frames, n, pieces, seqs, score, beam_size=beam))
    return "".join(parts), time.perf_counter() - t0


def forward_ctc(sess, pre, wav_path, segments):
    logps = []
    speech = 0.0
    peak = rss_mb()
    t0 = time.perf_counter()
    for seg in segments:
        audio = read_span(wav_path, seg["start"], seg["end"])
        speech += len(audio) / SR
        logps.append(ctc_logprobs(sess, pre, audio))
        peak = max(peak, rss_mb())
    return logps, time.perf_counter() - t0, speech, peak


def forward_tdt(model, wav_path, segments):
    encoded = []
    speech = 0.0
    peak = rss_mb()
    t0 = time.perf_counter()
    for seg in segments:
        audio = read_span(wav_path, seg["start"], seg["end"])
        speech += len(audio) / SR
        encoded.append(encode_tdt(model, audio))
        peak = max(peak, rss_mb())
    return encoded, time.perf_counter() - t0, speech, peak


def calibrate():
    segs = json.loads(SEGMENTS.read_text(encoding="utf-8"))["segments"][:1]
    pieces, blank = pieces_of(CTC_DIR / "tokens.txt")
    print("sherpa seg0", flush=True)
    hyp_s, sec_s, speech, peak_s, load_s = sherpa_greedy(segs, WAV)
    print(f"  {sec_s:.2f}s load {load_s:.2f}s rss {peak_s:.0f} {hyp_s[:160]}", flush=True)
    gc.collect()
    print("ort ctc seg0", flush=True)
    pre = nemo80()
    sess = ort.InferenceSession(
        str(CTC_DIR / "model.int8.onnx"), session_options(),
        providers=["CPUExecutionProvider"])
    audio = read_span(WAV, segs[0]["start"], segs[0]["end"])
    lp = ctc_logprobs(sess, pre, audio)
    print(f"  logp {lp.shape} mean {lp.mean():.3f} sumexp {np.exp(lp).sum(-1).mean():.3f}", flush=True)
    ids = ctc_decode.greedy(lp, blank)
    hyp_o = ctc_decode.ids_to_text(ids, pieces)
    print(f"  ort {hyp_o[:160]}", flush=True)
    print("  sherpa==ort", scoring.norm(hyp_s) == scoring.norm(hyp_o), flush=True)
    words = scoring.read_hotwords(HERE / "hotwords_136.txt")
    seqs, report = phrase_seqs(words, pieces)
    print("  encode", [(r["phrase"], len(r["sequences"])) for r in report], flush=True)
    t0 = time.perf_counter()
    beam0 = ctc_decode.ids_to_text(
        ctc_decode.prefix_beam(lp, blank, 32, 60, [], 0.0), pieces)
    beam2 = ctc_decode.ids_to_text(
        ctc_decode.prefix_beam(lp, blank, 32, 60, seqs, 2.0), pieces)
    print(f"  beam {time.perf_counter()-t0:.2f}s", flush=True)
    print(f"  beam0 {beam0[:160]}", flush=True)
    print(f"  beam2 {beam2[:160]}", flush=True)
    print("tdt seg0", flush=True)
    adapter = load_tdt()
    core = adapter.asr
    frames, n = encode_tdt(core, audio)
    ref_txt = adapter.recognize(audio, sample_rate=SR)
    ours = tdt_decode.greedy(core, frames, n, pieces)
    print(f"  onnx-asr {ref_txt[:120]}", flush=True)
    print(f"  ours     {ours[:120]}", flush=True)
    print("same", scoring.norm(ref_txt) == scoring.norm(ours), flush=True)


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("--calibrate", action="store_true")
    ap.add_argument("--skip-sherpa-full", action="store_true")
    ap.add_argument("--skip-pyctc", action="store_true")
    ap.add_argument("--skip-tdt-beam", action="store_true")
    ap.add_argument("--beam", type=int, default=32)
    ap.add_argument("--topk", type=int, default=60)
    ap.add_argument("--tdt-beam", type=int, default=4)
    args = ap.parse_args()
    if args.calibrate:
        calibrate()
        return

    words = scoring.read_hotwords(HERE / "hotwords_136.txt")
    negative = scoring.read_hotwords(HERE / "hotwords_negative.txt")
    chohyo = scoring.read_hotwords(HERE / "hotwords_chohyo.txt")
    snippets = json.loads(
        (HERE / "references" / "chohyo_snippets.json").read_text(encoding="utf-8"))
    pieces, blank = pieces_of(CTC_DIR / "tokens.txt")
    seqs, seq_report = phrase_seqs(words, pieces)
    neg_seqs, neg_report = phrase_seqs(negative, pieces)
    cho_seqs, cho_report = phrase_seqs(chohyo, pieces)
    (HERE / "results").mkdir(parents=True, exist_ok=True)
    (HERE / "results" / "tokenisation.json").write_text(
        json.dumps({"positive": seq_report, "negative": neg_report, "chohyo": cho_report},
                   ensure_ascii=False, indent=1), encoding="utf-8")
    failed = [r for r in seq_report if not r["sequences"]]
    print(f"tokenised {len(seqs)} sequences, phrases without pieces: "
          f"{[r['phrase'] for r in failed]}", flush=True)

    segs = json.loads(SEGMENTS.read_text(encoding="utf-8"))["segments"]
    rows = []
    ctc_size = file_mb([CTC_DIR / "model.int8.onnx", CTC_DIR / "tokens.txt"])
    tdt_size = file_mb([
        TDT_DIR / "encoder-model.int8.onnx",
        TDT_DIR / "decoder_joint-model.int8.onnx",
        TDT_DIR / "vocab.txt",
    ])

    if not args.skip_sherpa_full:
        print("sherpa ctc greedy full", flush=True)
        hyp, dec_s, speech, peak, load_s = sherpa_greedy(segs, WAV)
        rows.append(row_metrics(
            "sherpa CTC greedy_search", hyp, REF, words, dec_s, speech, ctc_size, peak,
            {"load_sec": round(load_s, 2), "runtime": "sherpa-onnx 2.0.4",
             "decoding": "greedy_search", "hotwords": "none (API rejects them)"}))
        gc.collect()

    print("ctc onnx forward", flush=True)
    pre = nemo80()
    sess = ort.InferenceSession(
        str(CTC_DIR / "model.int8.onnx"), session_options(),
        providers=["CPUExecutionProvider"])
    logps, fwd_s, speech, peak_fwd = forward_ctc(sess, pre, WAV, segs)
    print(f"  forward {fwd_s:.1f}s speech {speech:.1f}s frames0 {logps[0].shape}", flush=True)

    def add_ctc(name, hyp, dec_s, hot_desc, peak=None):
        rows.append(row_metrics(
            name, hyp, REF, words if "negative" not in name else negative,
            fwd_s + dec_s, speech, ctc_size, peak or max(peak_fwd, rss_mb()),
            {"forward_sec": round(fwd_s, 2), "decode_sec": round(dec_s, 2),
             "runtime": "onnxruntime 1.32.0 + nemo80 frontend",
             "decoding": hot_desc}))

    hyp, dec_s = decode_cached(logps, pieces, blank, [], "greedy", 0.0, args.beam, args.topk)
    add_ctc("ORT CTC greedy", hyp, dec_s, "greedy")
    hyp, dec_s = decode_cached(logps, pieces, blank, [], "beam", 0.0, args.beam, args.topk)
    add_ctc("ORT CTC prefix-beam", hyp, dec_s, f"prefix beam {args.beam} topk {args.topk}, no hotwords")
    for score in (1.0, 1.5, 2.0, 3.0):
        hyp, dec_s = decode_cached(logps, pieces, blank, seqs, "beam", score, args.beam, args.topk)
        add_ctc(f"ORT CTC prefix-beam hotword {score}", hyp, dec_s,
                f"prefix beam, hotword score {score} per token until the phrase completes")
    for score in (1.5, 3.0):
        hyp, dec_s = decode_cached(logps, pieces, blank, neg_seqs, "beam", score, args.beam, args.topk)
        add_ctc(f"ORT CTC prefix-beam negative {score}", hyp, dec_s,
                f"irrelevant hotwords, score {score}")

    if not args.skip_pyctc:
        try:
            hyp, dec_s = pyctc_decode(logps, pieces, None, 0.0, 16)
            add_ctc("pyctcdecode beam 16", hyp, dec_s, "pyctcdecode 0.5.0, no LM, <blk> mapped to blank")
            hyp, dec_s = pyctc_decode(logps, pieces, words, 10.0, 16)
            add_ctc("pyctcdecode hotword w10", hyp, dec_s, "pyctcdecode hotword_weight 10")
        except Exception as exc:
            print(f"pyctcdecode failed: {exc!r}", flush=True)
            rows.append({"name": "pyctcdecode", "error": repr(exc)})

    # Meeting snippets while the CTC session is still loaded.
    snippet_rows = []
    for sn in snippets:
        audio_segs = [{"start": sn["start"], "end": sn["end"], "id": sn["id"]}]
        slp, sfwd, sspeech, speak = forward_ctc(sess, pre, MEETING, audio_segs)
        for label, seq, score in (
            ("ctc greedy", [], 0.0),
            ("ctc beam", [], 0.0),
            ("ctc hot 1.5", cho_seqs, 1.5),
            ("ctc hot 3.0", cho_seqs, 3.0),
        ):
            kind = "greedy" if label == "ctc greedy" else "beam"
            hyp, dec_s = decode_cached(slp, pieces, blank, seq, kind, score, args.beam, args.topk)
            snippet_rows.append(row_metrics(
                f"{sn['id']} {label}", hyp, sn["reference"], chohyo,
                sfwd + dec_s, sspeech, ctc_size, max(speak, rss_mb()),
                {"note": sn["note"]}))
    del sess, pre, logps
    gc.collect()

    print("tdt load + encode", flush=True)
    adapter = load_tdt()
    model = adapter.asr
    encoded, enc_s, speech_t, peak_t = forward_tdt(model, WAV, segs)
    print(f"  encode {enc_s:.1f}s", flush=True)
    # onnx-asr's own greedy, for a reference row. It re-encodes.
    t0 = time.perf_counter()
    peak = peak_t
    parts = []
    spk = 0.0
    for seg in segs:
        audio = read_span(WAV, seg["start"], seg["end"])
        spk += len(audio) / SR
        parts.append(adapter.recognize(audio, sample_rate=SR).strip())
        peak = max(peak, rss_mb())
    oasr_s = time.perf_counter() - t0
    rows.append(row_metrics(
        "onnx-asr TDT greedy", "".join(parts), REF, words, oasr_s, spk, tdt_size, peak,
        {"runtime": "onnx-asr 0.13.0", "decoding": "TDT greedy, no hotword API"}))

    def add_tdt(name, mode, score, desc):
        hyp, dec_s = tdt_texts(model, encoded, pieces, seqs if score and "negative" not in name else (
            neg_seqs if "negative" in name else seqs), mode, score if "negative" not in name else score, args.tdt_beam)
        use_seqs_note = desc
        rows.append(row_metrics(
            name, hyp, REF, words if "negative" not in name else negative,
            enc_s + dec_s, speech_t, tdt_size, max(peak_t, rss_mb()),
            {"encode_sec": round(enc_s, 2), "decode_sec": round(dec_s, 2),
             "runtime": "onnxruntime TDT joint, research decoder",
             "decoding": use_seqs_note}))

    # Fix negative sequences: tdt_texts uses seqs unless name contains negative,
    # but the function selects seqs before the call. Handle explicitly.
    hyp, dec_s = tdt_texts(model, encoded, pieces, [], "greedy", 0.0, args.tdt_beam)
    rows.append(row_metrics(
        "TDT greedy (research loop)", hyp, REF, words, enc_s + dec_s, speech_t, tdt_size,
        max(peak_t, rss_mb()),
        {"encode_sec": round(enc_s, 2), "decode_sec": round(dec_s, 2),
         "decoding": "same loop as onnx-asr greedy"}))
    for score in (1.0, 1.5, 2.0, 3.0):
        hyp, dec_s = tdt_texts(model, encoded, pieces, seqs, "greedy", score, args.tdt_beam)
        rows.append(row_metrics(
            f"TDT greedy hotword logit {score}", hyp, REF, words, enc_s + dec_s, speech_t,
            tdt_size, max(peak_t, rss_mb()),
            {"encode_sec": round(enc_s, 2), "decode_sec": round(dec_s, 2),
             "decoding": f"greedy, +{score} on logits of hotword continuations"}))
    hyp, dec_s = tdt_texts(model, encoded, pieces, neg_seqs, "greedy", 1.5, args.tdt_beam)
    rows.append(row_metrics(
        "TDT greedy negative 1.5", hyp, REF, negative, enc_s + dec_s, speech_t, tdt_size,
        max(peak_t, rss_mb()),
        {"decoding": "greedy logit boost, irrelevant hotwords, score 1.5"}))

    if not args.skip_tdt_beam:
        for score, seq, label, wlist in (
            (0.0, [], "TDT modified beam", words),
            (1.5, seqs, "TDT modified beam hotword 1.5", words),
            (3.0, seqs, "TDT modified beam hotword 3.0", words),
        ):
            print(f"  {label}", flush=True)
            hyp, dec_s = tdt_texts(model, encoded, pieces, seq, "beam", score, args.tdt_beam)
            rows.append(row_metrics(
                label, hyp, REF, wlist, enc_s + dec_s, speech_t, tdt_size,
                max(peak_t, rss_mb()),
                {"encode_sec": round(enc_s, 2), "decode_sec": round(dec_s, 2),
                 "decoding": f"beam {args.tdt_beam}, token topk 8, all 5 durations, score {score}"}))

    for sn in snippets:
        audio = read_span(MEETING, sn["start"], sn["end"])
        t_enc = time.perf_counter()
        frames, n = encode_tdt(model, audio)
        enc_one = time.perf_counter() - t_enc
        speech_s = len(audio) / SR
        for label, seq, score, mode in (
            ("tdt greedy", [], 0.0, "greedy"),
            ("tdt hot 1.5", cho_seqs, 1.5, "greedy"),
            ("tdt hot 3.0", cho_seqs, 3.0, "greedy"),
        ):
            t1 = time.perf_counter()
            if mode == "greedy":
                hyp = tdt_decode.greedy(model, frames, n, pieces, seq, score)
            else:
                hyp = tdt_decode.modified_beam(
                    model, frames, n, pieces, seq, score, beam_size=args.tdt_beam)
            dec_s = time.perf_counter() - t1
            snippet_rows.append(row_metrics(
                f"{sn['id']} {label}", hyp, sn["reference"], chohyo,
                enc_one + dec_s, speech_s, tdt_size, rss_mb(),
                {"note": sn["note"]}))

    summary = {
        "threads": THREADS,
        "ctc_model": str(CTC_DIR),
        "tdt_model": str(TDT_DIR),
        "wav": str(WAV),
        "hotwords_136": words,
        "negative": negative,
        "rows": [{k: v for k, v in r.items() if k != "hypothesis"} | {"hypothesis": r.get("hypothesis", "")}
                 for r in rows],
        "snippets": snippet_rows,
    }
    out = HERE / "results" / "summary.json"
    out.write_text(json.dumps(summary, ensure_ascii=False, indent=1), encoding="utf-8")
    print(f"wrote {out}", flush=True)


if __name__ == "__main__":
    main()
