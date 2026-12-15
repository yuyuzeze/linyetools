"""Regenerates the kiku-ctc test fixtures (run with -I, needs numpy + kaldi-native-fbank==1.23.3).

  python -I make_fixtures.py fbank                 -> fbank_synth.bin
  python -I make_fixtures.py sparse <seg.f32> <out> -> top-80 log-probs per frame

fbank_synth.bin: knf 1.23.3 features with sherpa-onnx 2.0.4's NeMo CTC options for the synthetic
signal in `synth()` (the Rust test builds the same signal), per_feature normalised. f32 LE,
[frames, 80].

Sparse log-probs: u32 frames, u32 vocab, u32 k, then frames * k records of (u16 id, f32 logp),
LE. Ids outside the top k read back as (smallest kept value of that frame - 10).
"""
import struct
import sys

import numpy as np


def synth():
    n = np.arange(9600)
    x = 0.3 * np.sin(2 * np.pi * 440.0 * n / 16000) + 0.2 * np.sin(2 * np.pi * 1234.5 * n / 16000)
    state = 12345
    noise = np.empty(len(n))
    for i in range(len(n)):
        state = (state * 1103515245 + 12345) & 0x7FFFFFFF
        noise[i] = state / 0x7FFFFFFF * 2.0 - 1.0
    x = x + 0.05 * noise
    x[:1600] = 0.0  # 100 ms of digital silence exercises the log guard
    return x.astype(np.float32)


def fbank():
    import kaldi_native_fbank as knf
    o = knf.FbankOptions()
    fo = o.frame_opts
    fo.dither = 0.0
    fo.snip_edges = False
    fo.samp_freq = 16000
    fo.remove_dc_offset = False
    fo.preemph_coeff = 0.97
    fo.window_type = "hann"
    o.mel_opts.num_bins = 80
    o.mel_opts.low_freq = 0
    o.mel_opts.high_freq = 0
    o.mel_opts.is_librosa = True
    o.use_log_floor = False
    o.eps = float(np.finfo(np.float32).eps / 2)
    fb = knf.OnlineFbank(o)
    fb.accept_waveform(16000, synth().tolist())
    fb.input_finished()
    f = np.stack([np.array(fb.get_frame(i)) for i in range(fb.num_frames_ready)]).astype(np.float32)
    m = f.mean(0)
    v = ((f - m) ** 2).mean(0)
    f = ((f - m) / (np.sqrt(v) + 1e-5)).astype(np.float32)
    f.astype("<f4").tofile("fbank_synth.bin")
    print("fbank", f.shape)


def sparse(src, dst, vocab=3073, k=80):
    lp = np.fromfile(src, dtype="<f4").reshape(-1, vocab)
    with open(dst, "wb") as out:
        out.write(struct.pack("<III", lp.shape[0], vocab, k))
        for row in lp:
            ids = np.argsort(-row)[:k]
            for i in ids:
                out.write(struct.pack("<Hf", int(i), float(row[i])))
    print("sparse", lp.shape, "->", dst)


if __name__ == "__main__":
    if sys.argv[1] == "fbank":
        fbank()
    else:
        sparse(sys.argv[2], sys.argv[3])
