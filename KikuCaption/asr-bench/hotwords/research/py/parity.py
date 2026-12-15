import sys, json, wave, numpy as np, time
sys.path.insert(0, sys.argv[1])
import knf_ref, onnxruntime as ort, sherpa_onnx
MD=r'C:\Users\yuyuzeze\Desktop\testdata\kiku-models\sherpa\parakeet-tdt_ctc-0.6b-ja-int8'
WAV=r'C:\Users\yuyuzeze\Desktop\testdata\kiku-models\136_5min.wav'
SEG=sys.argv[2]
with wave.open(WAV) as w:
    a=np.frombuffer(w.readframes(w.getnframes()),dtype=np.int16).astype(np.float32)/32768
segs=json.load(open(SEG,encoding='utf-8'))['segments']
pieces={}
for line in open(MD+r'\tokens.txt',encoding='utf-8'):
    s,i=line.rstrip('\n').rsplit(' ',1); pieces[int(i)]=s
blank=[k for k,v in pieces.items() if v=='<blk>'][0]
so=ort.SessionOptions(); so.intra_op_num_threads=4
sess=ort.InferenceSession(MD+r'\model.int8.onnx',so,providers=['CPUExecutionProvider'])
rec=sherpa_onnx.OfflineRecognizer.from_nemo_ctc(model=MD+r'\model.int8.onnx',tokens=MD+r'\tokens.txt',num_threads=4,decoding_method='greedy_search')
same=0; n=0; out=[]
lim=int(sys.argv[3]) if len(sys.argv)>3 else len(segs)
for sg in segs[:lim]:
    x=a[int(sg['start']*16000):int(sg['end']*16000)]
    st=rec.create_stream(); st.accept_waveform(16000,x); rec.decode_stream(st); ref=st.result.text.strip()
    f=knf_ref.fbank(x)
    lp=sess.run(None,{'audio_signal':f.T[None],'length':np.array([f.shape[0]],dtype=np.int64)})[0][0]
    ids=lp[:f.shape[0]//8].argmax(1); toks=[]; prev=-1
    for i in ids:
        if i!=prev and i!=blank: toks.append(int(i))
        prev=i
    hyp=''.join(pieces[i] for i in toks).replace('\u2581',' ').strip()
    n+=1; same+= hyp==ref
    if hyp!=ref: out.append({'id':sg['id'],'sherpa':ref,'ours':hyp})
    if sg['id']==0:
        np.save(sys.argv[1]+'/seg0_feats.npy',f); np.save(sys.argv[1]+'/seg0_lp.npy',lp)
        print('seg0 sherpa:',ref); print('seg0 ours  :',hyp)
print(f'identical {same}/{n}')
json.dump(out,open(sys.argv[1]+'/parity_diff.json','w',encoding='utf-8'),ensure_ascii=False,indent=1)
