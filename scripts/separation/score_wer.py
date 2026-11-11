"""WER on overlapped 2-speaker mixes.
mixture: one transcript vs both references concatenated (best of the 2 orders);
separated/oracle: best speaker permutation of the two streams. Same denominator (|A|+|B|).
usage: score_wer.py <ref_asr.jsonl> [<sep_asr.jsonl> <label>]..."""
import json, re, sys, pathlib, numpy as np, jiwer
import os; ROOT = pathlib.Path(os.environ.get('SEPARATION_ROOT', '/Volumes/ExternalSSD/TaurscribeData/separation'))
def norm(t): return re.sub(r"[^a-z0-9' ]+", ' ', t.lower().replace('-', ' ')).split()
def errs(ref, hyp):
    if not ref: return len(hyp)
    o = jiwer.process_words(' '.join(ref), ' '.join(hyp) if hyp else '<empty>' )
    return o.substitutions + o.deletions + o.insertions - (0 if hyp else 1)
def load(p):
    d = {}
    for l in open(p):
        r = json.loads(l); d[r['path'].split('separation/')[-1]] = norm(r['text'])
    return d
ref = load(sys.argv[1])
def rows_for(kind, sep=None, label=None):
    out = {}
    for setname in ('clean', 'rev'):
        E = W = 0; per = []
        import os
        for m in json.load(open(ROOT / 'mixes' / setname / 'index.json'))[:int(os.environ.get('SUBSET', '1000'))]:
            A, B = norm(m['ref1']), norm(m['ref2']); n = len(A) + len(B)
            key = f"mixes/{setname}/{m['id']}"
            if kind == 'mix':
                h = ref[f'{key}/mix.wav']; e = min(errs(A + B, h), errs(B + A, h))
            else:
                if kind == 'oracle': h1, h2 = ref[f'{key}/s1.wav'], ref[f'{key}/s2.wav']
                else:
                    base = f"out/{label}/{setname}/{m['id']}"
                    h1, h2 = sep[f'{base}/est1.wav'], sep[f'{base}/est2.wav']
                e = min(errs(A, h1) + errs(B, h2), errs(A, h2) + errs(B, h1))
            E += e; W += n; per.append((m['overlap_s'] / m['seconds'], e / n))
        hi = [x[1] for x in per if x[0] >= 0.5]
        out[setname] = (100 * E / W, 100 * np.mean(hi) if hi else float('nan'), len(hi))
    return out
def show(name, r): print(f"{name:34s} " + '  '.join(f"{k}: WER {v[0]:5.1f}% (overlap>=50%: {v[1]:5.1f}%, n={v[2]})" for k, v in r.items()))
show('mixture (no separation)', rows_for('mix'))
show('oracle clean sources', rows_for('oracle'))
args = sys.argv[2:]
for i in range(0, len(args), 2):
    show(args[i + 1], rows_for('sep', load(args[i]), args[i + 1]))
