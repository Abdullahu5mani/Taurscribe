import sys, pathlib, numpy as np, soundfile as sf
import os; ROOT = pathlib.Path(os.environ.get('SEPARATION_ROOT', '/Volumes/ExternalSSD/TaurscribeData/separation'))
def si_sdri_mean_centered(e, r):
    """Mean-centered SI-SDRi. Not the example's no-mean `si_sdr_no_mean`."""
    e = e - e.mean(); r = r - r.mean(); a = e @ r / (r @ r + 1e-12); t = a * r; n = e - t
    return 10 * np.log10((t @ t + 1e-12) / (n @ n + 1e-12))
if __name__ == "__main__":
    for label in sys.argv[1:]:
        res = []
        for setname in ('clean', 'rev'):
            v = []
            for d in sorted((ROOT / 'mixes' / setname).iterdir()):
                if not d.is_dir(): continue
                m = sf.read(d / 'mix.wav')[0]; s1 = sf.read(d / 's1.wav')[0]; s2 = sf.read(d / 's2.wav')[0]
                o = ROOT / 'out' / label / setname / d.name
                e1 = sf.read(o / 'est1.wav')[0]; e2 = sf.read(o / 'est2.wav')[0]
                v.append(max(si_sdri_mean_centered(e1, s1) + si_sdri_mean_centered(e2, s2), si_sdri_mean_centered(e2, s1) + si_sdri_mean_centered(e1, s2)) / 2 - (si_sdri_mean_centered(m, s1) + si_sdri_mean_centered(m, s2)) / 2)
            res.append(f'{setname} {np.mean(v):5.2f} dB')
        print(f'{label:36s} SI-SDRi mean-centered ' + '  '.join(res))
