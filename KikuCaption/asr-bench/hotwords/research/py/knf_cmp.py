import sys, wave, json, numpy as np, kaldi_native_fbank as knf
sys.path.insert(0, sys.argv[1]); import knf_ref
WAV=r'C:\Users\yuyuzeze\Desktop\testdata\kiku-models\136_5min.wav'
with wave.open(WAV) as w:
    a=np.frombuffer(w.readframes(w.getnframes()),dtype=np.int16).astype(np.float32)/32768
x=a[int(0.358*16000):int(15.772*16000)]
o=knf.FbankOptions()
fo=o.frame_opts; fo.dither=0.0; fo.snip_edges=False; fo.samp_freq=16000; fo.frame_shift_ms=10; fo.frame_length_ms=25
fo.remove_dc_offset=False; fo.preemph_coeff=0.97; fo.window_type='hann'; fo.round_to_power_of_two=True
o.mel_opts.num_bins=80; o.mel_opts.low_freq=0; o.mel_opts.high_freq=0; o.mel_opts.is_librosa=True
o.use_log_floor=False; o.eps=float(np.finfo(np.float32).eps/2)
print(o)
fb=knf.OnlineFbank(o); fb.accept_waveform(16000, x.tolist()); fb.input_finished()
F=np.stack([np.array(fb.get_frame(i)) for i in range(fb.num_frames_ready)]).astype(np.float32)
m=F.mean(0); v=((F-m)**2).mean(0); Fn=(F-m)/(np.sqrt(v)+1e-5)
R=knf_ref.fbank(x)
print('frames knf',F.shape,'ref',R.shape)
print('max abs diff normalized', np.abs(Fn-R).max())
d=np.abs(Fn-R).max(1); print('worst frames', np.argsort(-d)[:5], d[np.argsort(-d)[:5]])
np.save(sys.argv[1]+'/seg0_knf.npy', Fn)
