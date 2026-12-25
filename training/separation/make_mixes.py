"""Build a deterministic 2-speaker overlap set from LibriSpeech test-clean (16 kHz).
Each mix: utterance A at t=0, utterance B from a different speaker starting so that
overlap is 30-100% of the shorter one; relative level uniform in [-3, 3] dB.
Variant 'rev' convolves each source with a synthetic room impulse response
(exponential-decay noise, RT60 0.2-0.6 s) and adds 20-30 dB SNR noise, to resemble
meeting rooms. Writes mix.wav, s1.wav, s2.wav (sources as heard in the mix) and meta.json."""
import json, random, sys, pathlib, numpy as np, soundfile as sf
import os; root = pathlib.Path(os.environ.get('LIBRISPEECH_TEST_CLEAN', '/Volumes/ExternalSSD/TaurscribeData/librispeech/LibriSpeech/test-clean'))
out = pathlib.Path(sys.argv[1]); n = int(sys.argv[2]); variant = sys.argv[3]
rng = random.Random(1234 if variant == 'clean' else 4321); nrng = np.random.default_rng(7)
utts = []
for t in sorted(root.glob('*/*/*.trans.txt')):
    spk = t.parent.parent.name
    for line in t.read_text().splitlines():
        uid, text = line.split(' ', 1)
        utts.append((spk, t.parent / f'{uid}.flac', text))
by_len = [u for u in utts if 4 <= sf.info(u[1]).duration <= 12]
def rir(sr=16000):
    rt60 = rng.uniform(0.2, 0.6); L = int(rt60 * sr)
    t = np.arange(L) / sr
    h = nrng.standard_normal(L) * np.exp(-6.9 * t / rt60)
    h[0] = 1.0 * max(1, np.abs(h[:50]).max()); h /= np.sqrt((h**2).sum())
    return h
def rms(x): return np.sqrt((x**2).mean() + 1e-12)
out.mkdir(parents=True, exist_ok=True); metas = []
for i in range(n):
    while True:
        a, b = rng.sample(by_len, 2)
        if a[0] != b[0]: break
    xa, _ = sf.read(a[1], dtype='float32'); xb, _ = sf.read(b[1], dtype='float32')
    if variant == 'rev':
        xa = np.convolve(xa, rir())[: len(xa) + 4000].astype(np.float32)
        xb = np.convolve(xb, rir())[: len(xb) + 4000].astype(np.float32)
    xa /= rms(xa); xb /= rms(xb)
    xb *= 10 ** (rng.uniform(-3, 3) / 20)
    short = min(len(xa), len(xb)); ov = rng.uniform(0.3, 1.0) * short
    off = int(max(0, len(xa) - ov))
    L = max(len(xa), off + len(xb))
    s1 = np.zeros(L, np.float32); s2 = np.zeros(L, np.float32)
    s1[: len(xa)] = xa; s2[off: off + len(xb)] = xb
    mix = s1 + s2
    if variant == 'rev':
        noise = nrng.standard_normal(L).astype(np.float32)
        noise *= rms(mix) / rms(noise) * 10 ** (-rng.uniform(20, 30) / 20); mix = mix + noise
    g = 0.7 / np.abs(mix).max(); mix *= g; s1 *= g; s2 *= g
    d = out / f'{i:03d}'; d.mkdir(exist_ok=True)
    for name, x in (('mix', mix), ('s1', s1), ('s2', s2)): sf.write(d / f'{name}.wav', x, 16000, subtype='FLOAT')
    ov_start, ov_end = off, min(len(xa), off + len(xb))
    m = dict(id=f'{i:03d}', ref1=a[2], ref2=b[2], spk1=a[0], spk2=b[0], seconds=L/16000,
             overlap_s=(ov_end-ov_start)/16000, overlap_start=ov_start/16000, overlap_end=ov_end/16000)
    json.dump(m, open(d / 'meta.json', 'w')); metas.append(m)
json.dump(metas, open(out / 'index.json', 'w'), indent=1)
print(len(metas), 'mixes; mean overlap', np.mean([m['overlap_s'] / m['seconds'] for m in metas]))
