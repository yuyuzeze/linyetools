"""sherpa-onnx 2.0.4 adapter for the multilang candidates (see fetch.sh for the files).

Env:
  ML_MODEL     one of MODELS below
  ML_LANG      language hint for SenseVoice ("zh", "en", "auto"; default "auto")
  ML_HOTWORDS  optional hotword file (one term per line, optional " :score"); transducers only.
               Terms are cut into tokens.txt pieces here (fewest pieces, with a leading word
               marker), the same way the app does it, so no bpe.vocab is needed.
  ML_HOTWORD_SCORE  default 1.5
  ML_BEAM      max_active_paths for modified_beam_search (default 4)
Runs in the hotwords/ venv (sherpa-onnx 2.0.4, the version the app pins).
"""
import os
import pathlib
import tempfile

import numpy as np
import sherpa_onnx

HERE = pathlib.Path(__file__).resolve().parent
M = HERE / "models"
SR = 16000
WORD = "\u2581"

MODELS = {
    "parakeet-v3": dict(kind="nemo_transducer", dir="sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8",
                        hf="nvidia/parakeet-tdt-0.6b-v3", arch="FastConformer + TDT transducer, 0.6B"),
    "parakeet-ultra": dict(kind="nemo_transducer", dir="sherpa-onnx-nemo-parakeet-tdt-0.6b-ultra-int8",
                           hf="moondream Parakeet Ultra (post-trained parakeet-tdt-0.6b-v3)",
                           arch="FastConformer + TDT transducer, 0.6B"),
    "parakeet-110m-ctc": dict(kind="nemo_ctc", dir="sherpa-onnx-nemo-parakeet_tdt_ctc_110m-en-36000-int8",
                              hf="nvidia/parakeet-tdt_ctc-110m", arch="FastConformer, CTC branch, 110M"),
    "sense-voice": dict(kind="sense_voice", dir="sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2025-09-09",
                        hf="ASLP-lab/WSYue-ASR sensevoice_small_yue (SenseVoiceSmall fine-tuned on Cantonese)",
                        arch="SANM encoder, CTC, 234M"),
    "sense-voice-2024": dict(kind="sense_voice", dir="sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17",
                             hf="FunAudioLLM/SenseVoiceSmall (original, 2024-07-17)", arch="SANM encoder, CTC, 234M"),
    "paraformer-zh": dict(kind="paraformer", dir="sherpa-onnx-paraformer-zh-int8-2025-10-07",
                          hf="funasr/paraformer-zh (2025-10-07 sherpa export)", arch="Paraformer (NAR), 220M"),
    "fire-red-asr2-ctc": dict(kind="fire_red_ctc", dir="sherpa-onnx-fire-red-asr2-ctc-zh_en-int8-2026-02-25",
                              hf="FireRedTeam/FireRedASR2 (CTC)", arch="Conformer encoder, CTC"),
    "zipformer-ctc-zh": dict(kind="zipformer_ctc", dir="sherpa-onnx-zipformer-ctc-zh-int8-2025-07-03",
                             hf="k2-fsa icefall zipformer CTC zh (2025-07-03)", arch="Zipformer, CTC"),
    "x-asr": dict(kind="transducer", dir="sherpa-onnx-x-asr-zipformer-transducer-zh-en-punct-int8-2026-06-03",
                  hf="GilgameshWind/X-ASR-zh-en (offline, punct; GitHub release tarball)", arch="Zipformer transducer"),
    # Same model as files on Hugging Face (csukuangfj2/...-punct-int8-2026-06-03 @ ce812cc0). Its
    # encoder/decoder differ from the release tarball's (another export), so it is measured too.
    "x-asr-hf": dict(kind="transducer", dir="x-asr-hf",
                     hf="GilgameshWind/X-ASR-zh-en (offline, punct; Hugging Face files)", arch="Zipformer transducer"),
}


def pick(d, *patterns):
    for p in patterns:
        hits = sorted(d.glob(p))
        if hits:
            return str(hits[0])
    raise FileNotFoundError(f"{d}: none of {patterns}")


def load_tokens(path):
    table = {}
    for line in pathlib.Path(path).read_text(encoding="utf-8").splitlines():
        if not line:
            continue
        piece, _, idx = line.rpartition(" ")
        table.setdefault(piece, int(idx))
    return table


def cut(text, table):
    """Fewest-pieces cut of `text` over tokens.txt, or None."""
    maxlen = max(len(p) for p in table)
    n = len(text)
    best = [None] * (n + 1)
    best[n] = []
    for i in range(n - 1, -1, -1):
        for L in range(min(maxlen, n - i), 0, -1):
            piece = text[i:i + L]
            if piece in table and best[i + L] is not None:
                cand = [piece] + best[i + L]
                if best[i] is None or len(cand) < len(best[i]):
                    best[i] = cand
    return best[0]


def is_cjk(ch):
    return "\u3040" <= ch <= "\u30ff" or "\u3400" <= ch <= "\u9fff" or "\uf900" <= ch <= "\ufaff"


def cjk_words(term):
    """Every CJK character as its own word (icefall's tokenize_by_CJK_char), so models whose
    pieces are `▁的`, `▁我`, ... can spell it."""
    out, prev_cjk = "", False
    for ch in term:
        if is_cjk(ch):
            out += " " + ch + " "
        else:
            out += ch
    return " ".join(out.split())


def tokenized_hotwords(src, tokens):
    """Hotword file with every term written as tokens.txt pieces. A sequence is kept only when
    sherpa will use it as is: it starts with a `▁` piece, or every piece is one character."""
    table = load_tokens(tokens)
    lines = []
    for raw in pathlib.Path(src).read_text(encoding="utf-8").splitlines():
        raw = raw.strip()
        if not raw or raw.startswith("#"):
            continue
        term, score = raw, ""
        if " :" in raw:
            term, score = raw.rsplit(" :", 1)
            score = f" :{score}"
        seen = []
        bases = [term.replace(" ", WORD), cjk_words(term).replace(" ", WORD)]
        forms = list(dict.fromkeys(f for b in bases for f in (b, b.lower(), b[:1].upper() + b[1:].lower())))
        # Word-start cuts first; a cut without a leading marker only when none exists (models
        # whose pieces carry no marker), and then only if it is single characters.
        for marked in (True, False):
            for form in forms:
                pieces = cut(WORD + form.lstrip(WORD) if marked else form, table)
                if not pieces:
                    continue
                ok = pieces[0].startswith(WORD) if marked else all(len(p) == 1 for p in pieces)
                key = " ".join(pieces)
                if ok and key not in seen:
                    seen.append(key)
            if seen:
                break
        lines.extend(k + score for k in seen[:8])
    fd, path = tempfile.mkstemp(suffix=".txt", text=True)
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")
    return path, len(lines)


class Adapter:
    def __init__(self, num_threads: int):
        self.key = os.environ.get("ML_MODEL", "parakeet-v3")
        spec = MODELS[self.key]
        d = M / spec["dir"]
        self.dir = d
        self.spec = spec
        self.num_threads = num_threads
        self.lang = os.environ.get("ML_LANG", "auto")
        hot = os.environ.get("ML_HOTWORDS", "")
        score = float(os.environ.get("ML_HOTWORD_SCORE", "1.5"))
        beam = int(os.environ.get("ML_BEAM", "4"))
        self.hotwords = None
        kind = spec["kind"]
        common = dict(num_threads=num_threads, provider="cpu")
        if kind in ("nemo_transducer", "transducer"):
            tokens = str(d / "tokens.txt")
            kw = dict(encoder=pick(d, "encoder*.int8.onnx", "encoder*.onnx"),
                      decoder=pick(d, "decoder*.int8.onnx", "decoder*.onnx"),
                      joiner=pick(d, "joiner*.int8.onnx", "joiner*.onnx"),
                      tokens=tokens, sample_rate=SR, model_type=kind, **common)
            if kind == "nemo_transducer":
                kw["feature_dim"] = 128
            if hot:
                vocab = d / "bpe.vocab"
                if os.environ.get("ML_HOTWORDS_BPE") == "1" and vocab.is_file():
                    # sherpa encodes the raw terms with the model's own SentencePiece vocabulary.
                    # One line it cannot encode (e.g. a comment) drops the whole list, so only
                    # the terms are passed.
                    terms = [l.strip() for l in pathlib.Path(hot).read_text(encoding="utf-8").splitlines()
                             if l.strip() and not l.strip().startswith("#")]
                    fd, path = tempfile.mkstemp(suffix=".txt", text=True)
                    with os.fdopen(fd, "w", encoding="utf-8") as f:
                        f.write("\n".join(terms) + "\n")
                    n = None
                    kw.update(modeling_unit="bpe", bpe_vocab=str(vocab))
                else:
                    path, n = tokenized_hotwords(hot, tokens)
                self.hotwords = {"file": os.path.basename(hot), "sequences": n, "score": score, "beam": beam,
                                 "encoding": "bpe.vocab" if n is None else "tokens.txt cut"}
                kw.update(decoding_method="modified_beam_search", max_active_paths=beam,
                          hotwords_file=path, hotwords_score=score)
            self.rec = sherpa_onnx.OfflineRecognizer.from_transducer(**kw)
        elif kind == "nemo_ctc":
            self.rec = sherpa_onnx.OfflineRecognizer.from_nemo_ctc(
                model=pick(d, "model.int8.onnx", "*.onnx"), tokens=str(d / "tokens.txt"), **common)
        elif kind == "sense_voice":
            self.rec = sherpa_onnx.OfflineRecognizer.from_sense_voice(
                model=pick(d, "model.int8.onnx"), tokens=str(d / "tokens.txt"),
                language="" if self.lang == "auto" else self.lang, use_itn=True, **common)
        elif kind == "paraformer":
            self.rec = sherpa_onnx.OfflineRecognizer.from_paraformer(
                paraformer=pick(d, "model.int8.onnx"), tokens=str(d / "tokens.txt"), **common)
        elif kind == "fire_red_ctc":
            self.rec = sherpa_onnx.OfflineRecognizer.from_fire_red_asr_ctc(
                model=pick(d, "*.int8.onnx", "*.onnx"), tokens=str(d / "tokens.txt"), **common)
        elif kind == "zipformer_ctc":
            self.rec = sherpa_onnx.OfflineRecognizer.from_zipformer_ctc(
                model=pick(d, "model.int8.onnx", "*.int8.onnx"), tokens=str(d / "tokens.txt"), **common)
        else:
            raise ValueError(kind)
        suffix = " +hotwords" if self.hotwords else ""
        self.name = f"{self.key} (sherpa-onnx int8){suffix}"
        self.langs = []

    def transcribe(self, audio) -> str:
        s = self.rec.create_stream()
        s.accept_waveform(SR, np.ascontiguousarray(audio, dtype=np.float32))
        self.rec.decode_stream(s)
        lang = getattr(s.result, "lang", "")
        if lang:
            self.langs.append(lang)
        return s.result.text.strip()

    def info(self) -> dict:
        files = {f.name: f.stat().st_size for f in self.dir.iterdir()
                 if f.suffix in (".onnx", ".txt", ".model", ".weights") and f.name != "README.md"}
        return {
            "model": self.spec["hf"],
            "runtime": f"sherpa-onnx {sherpa_onnx.__version__}",
            "model_files_bytes": files,
            "model_size_mb": round(sum(v for k, v in files.items() if k.endswith(".onnx") or k == "tokens.txt") / 2**20, 1),
            "precision": "int8",
            "architecture": self.spec["arch"],
            "decoding": "modified_beam_search" if self.hotwords else "greedy",
            "hotwords": self.hotwords,
            "language_hint": self.lang,
            "detected_languages": {l: self.langs.count(l) for l in sorted(set(self.langs))},
            "threads": self.num_threads,
        }
