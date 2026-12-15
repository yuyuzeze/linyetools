import sys, json, numpy as np
sys.path.insert(0, sys.argv[1])
import ctc_decode as cd
MD=r'C:\Users\yuyuzeze\Desktop\testdata\kiku-models\sherpa\parakeet-tdt_ctc-0.6b-ja-int8'
pieces, blank = cd.load_pieces(MD+r'\tokens.txt')
lp = np.fromfile(sys.argv[2], dtype='<f4').reshape(-1, len(pieces))
words=[l.strip() for l in open(sys.argv[1]+r'\hotwords_136.txt',encoding='utf-8') if l.strip() and not l.startswith('#')]
seqs,_ = cd.encode_phrases(words, pieces)
print('seqs', len(seqs))
d=json.load(open(sys.argv[3],encoding='utf-8'))['rows'][0]
for sc,key in [(0.0,'ort_beam0'),(3.0,'ort_beam3')]:
    py = cd.ids_to_text(cd.prefix_beam(lp, blank, 32, 60, seqs, sc), pieces)
    print(sc, 'py==rust', py==d[key]); 
    if py!=d[key]: print(' PY', py); print(' RS', d[key])
print('greedy py==rust', cd.ids_to_text(cd.greedy(lp,blank),pieces)==d['ort_greedy'])
