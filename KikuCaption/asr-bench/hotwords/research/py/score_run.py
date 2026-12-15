import sys, json, pathlib
sys.path.insert(0, sys.argv[2])
import scoring
ref = pathlib.Path(sys.argv[3]).read_text(encoding='utf-8')
words = scoring.read_hotwords(pathlib.Path(sys.argv[2]) / 'hotwords_136.txt')
d = json.load(open(sys.argv[1], encoding='utf-8'))
out = {}
for k in [k for k in ['sherpa', 'ort_greedy', 'ort_beam0', 'ort_beam3', 'ort_beam2_guard', 'ort_beam3_guard'] if k in d['rows'][0] and d['rows'][0][k]]:
    hyp = ''.join(r[k] for r in d['rows'])
    c = scoring.cer_of(hyp, ref); h = scoring.hotword_stats(hyp, ref, words)
    out[k] = {'cer': round(c['cer']*100, 2), 'recall': f"{h['matched']}/{h['ref_occurrences']}", 'false_ins': h['false_insertions']}
    print(k, out[k])
json.dump(out, open(sys.argv[1].replace('.json', '_score.json'), 'w'), indent=1)
