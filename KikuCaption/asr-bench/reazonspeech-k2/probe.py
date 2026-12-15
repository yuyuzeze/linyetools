import json, sys, wave, numpy as np, importlib.util
sys.stdout.reconfigure(encoding="utf-8")
sys.path.insert(0, "common")
spec = importlib.util.spec_from_file_location("a", "reazonspeech-k2/adapter.py"); m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
A = m.Adapter(4)
with wave.open("data/136_5min.wav") as w: au = np.frombuffer(w.readframes(w.getnframes()), np.int16).astype(np.float32)/32768
segs = json.load(open("data/segments.json"))["segments"]
for i in [0, 3, 4]:
    s = segs[i]; a = au[int(s["start"]*16000):int(s["end"]*16000)]
    print(i, s["start"], s["end"], "peak", np.abs(a).max())
    print("  full      ", A.transcribe(a))
    for scale in [0.5, 2.0]:
        print("  x%.1f      " % scale, A.transcribe(a*scale))
    for t in range(0, len(a), 16000*5):
        print("  5s chunk", t//16000, A.transcribe(a[t:t+16000*5]))
