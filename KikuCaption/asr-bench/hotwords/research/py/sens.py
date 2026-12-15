import sys, numpy as np
sys.argv=[sys.argv[0], sys.argv[1], 'base']
exec(open(__file__.replace('sens.py','variants.py'),encoding='utf-8').read().split("V={")[0])
rng=np.random.default_rng(0)
base=[]; 
for r in run:
    x=a[int(r['start']*16000):int(r['end']*16000)]; base.append((x,feats(x)))
b0=[decode(f) for x,f in base]
print('base==sherpa', sum(t==r['sherpa'] for t,r in zip(b0,run)))
for eps in [1e-7,1e-6,1e-5,1e-4]:
    ch=0
    for (x,f),t in zip(base,b0):
        ch+= decode(f+rng.standard_normal(f.shape).astype(np.float32)*eps)!=t
    print(f'feature noise {eps}: {ch}/23 segments change')
# float64 normalization instead of float32
ch=0
for (x,f),t,r in zip(base,b0,run):
    o=knf.FbankOptions(); fo=o.frame_opts; fo.dither=0.0; fo.snip_edges=False; fo.remove_dc_offset=False; fo.window_type='hann'
    o.mel_opts.num_bins=80; o.mel_opts.low_freq=0; o.mel_opts.high_freq=0; o.mel_opts.is_librosa=True; o.use_log_floor=False; o.eps=float(np.finfo(np.float32).eps/2)
    fb=knf.OnlineFbank(o); fb.accept_waveform(16000,x.tolist()); fb.input_finished()
    F=np.stack([np.array(fb.get_frame(i)) for i in range(fb.num_frames_ready)]).astype(np.float64)
    m=F.mean(0); v=((F-m)**2).mean(0); g=((F-m)/(np.sqrt(v)+1e-5)).astype(np.float32)
    ch+= decode(g)==r['sherpa']
print('float64-normalised == sherpa:', ch)
