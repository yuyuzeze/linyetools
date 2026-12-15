import sys, wave, json, numpy as np, kaldi_native_fbank as knf, onnxruntime as ort
WAV=r'C:\Users\yuyuzeze\Desktop\testdata\kiku-models\136_5min.wav'
MD=r'C:\Users\yuyuzeze\Desktop\testdata\kiku-models\sherpa\parakeet-tdt_ctc-0.6b-ja-int8'
run=json.load(open(sys.argv[1],encoding='utf-8'))['rows']
with wave.open(WAV) as w:
    a=np.frombuffer(w.readframes(w.getnframes()),dtype=np.int16).astype(np.float32)/32768
pieces={}
for line in open(MD+r'\tokens.txt',encoding='utf-8'):
    s,i=line.rstrip('\n').rsplit(' ',1); pieces[int(i)]=s
blank=[k for k,v in pieces.items() if v=='<blk>'][0]
so=ort.SessionOptions(); so.intra_op_num_threads=4
sess=ort.InferenceSession(MD+r'\model.int8.onnx',so,providers=['CPUExecutionProvider'])
def feats(x, log_floor=False, sample_var=False, dc=False, preemph=0.97, window='hann', trunc=True, scale=1.0, eps=None, highf=0, lowf=0, librosa=True):
    o=knf.FbankOptions(); fo=o.frame_opts
    fo.dither=0.0; fo.snip_edges=False; fo.samp_freq=16000; fo.remove_dc_offset=dc; fo.preemph_coeff=preemph; fo.window_type=window
    o.mel_opts.num_bins=80; o.mel_opts.low_freq=lowf; o.mel_opts.high_freq=highf; o.mel_opts.is_librosa=librosa
    if not log_floor: o.use_log_floor=False; o.eps=float(np.finfo(np.float32).eps/2) if eps is None else eps
    fb=knf.OnlineFbank(o); fb.accept_waveform(16000,(x*scale).tolist()); fb.input_finished()
    F=np.stack([np.array(fb.get_frame(i)) for i in range(fb.num_frames_ready)]).astype(np.float32)
    m=F.mean(0); v=((F-m)**2).mean(0)
    if sample_var: v=v*len(F)/(len(F)-1)
    return ((F-m)/(np.sqrt(v)+1e-5)).astype(np.float32)
def decode(f, trunc=True):
    lp=sess.run(None,{'audio_signal':f.T[None],'length':np.array([f.shape[0]],dtype=np.int64)})[0][0]
    if trunc: lp=lp[:f.shape[0]//8]
    ids=lp.argmax(1); toks=[]; prev=-1
    for i in ids:
        if i!=prev and i!=blank: toks.append(int(i))
        prev=i
    return ''.join(pieces[i] for i in toks).replace('\u2581',' ').strip()
V={'base':{}, 'log_floor':{'log_floor':True}, 'sample_var':{'sample_var':True}, 'dc':{'dc':True}, 'povey':{'window':'povey'},
   'hanning_sym':{'window':'hanning'}, 'no_preemph':{'preemph':0.0}, 'kaldi_mel':{'librosa':False}, 'scale32768':{'scale':32768.0}}
sel=sys.argv[2].split(',') if len(sys.argv)>2 else list(V)
for name in sel:
    kw=V[name]; same=0
    for r in run:
        x=a[int(r['start']*16000):int(r['end']*16000)]
        same+= decode(feats(x,**kw))==r['sherpa']
    print(name, same, '/', len(run), flush=True)
