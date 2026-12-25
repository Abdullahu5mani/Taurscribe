"""Compare the exported SEAL ONNX (+ torch iSTFT) with the full PyTorch model on
every 4 s chunk (2 s hop) of the first mixes; prints the worst agreement."""
import sys, os, glob, pathlib, torch, numpy as np, soundfile as sf, onnxruntime as ort
sys.argv = ['x', '/dev/null']
ROOT = pathlib.Path(os.environ.get('SEPARATION_ROOT', '/Volumes/ExternalSSD/TaurscribeData/separation'))
src = open(pathlib.Path(__file__).with_name('export_seal.py')).read().split("core = Core(m).eval()")[0]
exec(src)
m = globals()["m"]  # the PyTorch model export_seal.py builds
s = ort.InferenceSession(str(ROOT / 'onnx/seal_small_compact.onnx'))
def agree(a, b): a = a.ravel(); b = b.ravel(); return 10 * np.log10((b @ b) / ((a - b) @ (a - b) + 1e-20))
scores = []
for f in sorted(glob.glob(str(ROOT / 'mixes/*/*/mix.wav')))[: int(os.environ.get('N_MIXES', '40'))]:
    x = sf.read(f, dtype='float32')[0]
    for st in range(0, max(1, len(x) - 64000 + 1), 32000):
        seg = torch.from_numpy(np.pad(x[st:st + 64000], (0, max(0, 64000 - len(x[st:st + 64000])))))[None]
        spec = torch.stft(seg, 512, 256, 512, window=torch.hann_window(512), center=True, return_complex=True)
        ri = torch.stack([spec.real.permute(0, 2, 1), spec.imag.permute(0, 2, 1)], 1)
        with torch.no_grad(): full = m(seg)[0].numpy()
        y = s.run(None, {'spec': ri.numpy()})[0][0]
        w = torch.istft(torch.complex(torch.from_numpy(y[:, 0]), torch.from_numpy(y[:, 1])).permute(0, 2, 1), 512, 256, 512, window=torch.hann_window(512), center=True, length=64000).numpy()
        scores.append(agree(w, full))
print('chunks', len(scores), 'worst dB', round(min(scores), 1), 'median dB', round(float(np.median(scores)), 1))
