"""numpy re-implementation of sherpa-onnx 2.0.4's NeMo CTC frontend (knf 1.23.3 fbank)."""
import numpy as np, math

def slaney_mel(f):
    f = np.asarray(f, dtype=np.float64)
    min_log_hz, lin_slope = 1000.0, 200.0/3
    min_log_mel = min_log_hz / lin_slope
    logstep = math.log(6.4) / 27.0
    return np.where(f >= min_log_hz, min_log_mel + np.log(np.maximum(f, 1e-10)/min_log_hz)/logstep, f/lin_slope)

def inv_slaney_mel(m):
    m = np.asarray(m, dtype=np.float64)
    min_log_hz, lin_slope = 1000.0, 200.0/3
    min_log_mel = min_log_hz / lin_slope
    logstep = math.log(6.4) / 27.0
    return np.where(m >= min_log_mel, min_log_hz*np.exp(logstep*(m-min_log_mel)), m*lin_slope)

def mel_banks(num_bins=80, n_fft=512, sr=16000, low=0.0, high=8000.0):
    nfb = n_fft // 2
    mlo, mhi = slaney_mel(low), slaney_mel(high)
    delta = (mhi - mlo) / (num_bins + 1)
    W = np.zeros((num_bins, nfb + 1), dtype=np.float32)
    width = sr / n_fft
    for b in range(num_bins):
        l, c, r = [float(inv_slaney_mel(mlo + (b + k) * delta)) for k in range(3)]
        for i in range(nfb + 1):
            hz = width * i
            if l < hz < r:
                w = (hz - l)/(c - l) if hz <= c else (r - hz)/(r - c)
                w *= 2/(r - l)
                W[b, i] = w
    return W

def fbank(x, sr=16000):
    x = np.asarray(x, dtype=np.float32)
    shift, length, nfft = 160, 400, 512
    n = len(x)
    T = (n + shift//2) // shift
    win = (0.5 - 0.5*np.cos(2*np.pi*np.arange(length)/length)).astype(np.float32)  # periodic hann
    W = mel_banks()
    feats = np.zeros((T, 80), dtype=np.float32)
    for f in range(T):
        start = shift*f + shift//2 - length//2
        idx = np.arange(start, start+length)
        # reflection: -1 -> 0, -2 -> 1, n -> n-1
        while True:
            neg = idx < 0
            idx[neg] = -idx[neg] - 1
            big = idx >= n
            idx[big] = 2*n - 1 - idx[big]
            if not (neg.any() or big.any()):
                break
        fr = x[idx].astype(np.float32).copy()
        # preemphasis (no dither, no dc removal)
        fr[1:] = fr[1:] - 0.97*fr[:-1]
        fr[0] = fr[0] - 0.97*fr[0]
        fr *= win
        buf = np.zeros(nfft, dtype=np.float32); buf[:length] = fr
        spec = np.fft.rfft(buf)
        p = (spec.real**2 + spec.imag**2).astype(np.float32)
        feats[f] = np.log(W @ p + np.float32(2.0**-24))
    mean = feats.mean(0)
    var = ((feats - mean)**2).mean(0)
    feats = (feats - mean) / (np.sqrt(var) + 1e-5)
    return feats.astype(np.float32)
