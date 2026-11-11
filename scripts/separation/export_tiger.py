"""Export TIGER's separator core to ONNX. STFT/iSTFT stay outside (done in Rust):
input  spec  [1, 2, 321, T]  real/imag of torch.stft(n_fft=640, hop=160, hann, center=True, reflect)
output est   [1, 2, 2, 321, T]  (source, real/imag, freq, frame)
T is fixed at 400 frames (63,840 samples, ~4 s) at 16 kHz (the app pads the last window)."""
import sys, json, pathlib, torch, numpy as np
import os; ROOT = pathlib.Path(os.environ.get('SEPARATION_ROOT', '/Volumes/ExternalSSD/TaurscribeData/separation')); sys.path.insert(0, str(ROOT / 'dl/tigermin'))
from look2hear.models.tiger import TIGER
import look2hear.models.tiger as tiger_mod, torch.nn.functional as F_
def _adaptive_avg_pool1d(x, output_size):
    # Exact adaptive average pooling as a constant matrix (export-friendly).
    L = x.shape[-1]; L = int(L); n = int(output_size) if not isinstance(output_size, (list, tuple)) else int(output_size[0])
    P = torch.zeros(L, n)
    for i in range(n):
        a = (i * L) // n; b = -((-(i + 1) * L) // n); P[a:b, i] = 1.0 / (b - a)
    return x @ P.to(x.dtype)
class _FProxy:
    def __getattr__(self, k): return _adaptive_avg_pool1d if k == 'adaptive_avg_pool1d' else getattr(F_, k)
from safetensors.torch import load_file
repo, out, T = sys.argv[1], sys.argv[2], int(sys.argv[3]) if len(sys.argv) > 3 else 400
cfg = json.load(open(ROOT / f'dl/hf/{repo}/config.json'))
m = TIGER(**cfg); m.load_state_dict(load_file(ROOT / f'dl/hf/{repo}/model.safetensors')); m.eval()

class Core(torch.nn.Module):
    def __init__(s, m): super().__init__(); s.m = m
    def forward(s, spec_ri):
        m = s.m; B = 1; T = spec_ri.shape[-1]
        feats, bands = [], []; idx = 0
        for i, bw in enumerate(m.band_width):
            band = spec_ri[:, :, idx:idx + bw]; bands.append(band); idx += bw
            feats.append(m.BN[i](band.reshape(B, bw * 2, T)))
        x = torch.stack(feats, 1)
        y = m.separator(x).view(B, m.nband, m.feature_dim, T)
        outs = []
        for i, bw in enumerate(m.band_width):
            o = m.mask[i](y[:, i]).view(B, 2, 2, m.num_output, bw, T)
            mask = o[:, 0] * torch.sigmoid(o[:, 1])
            mr, mi = mask[:, 0], mask[:, 1]
            mr = mr - (mr.sum(1, keepdim=True) - 1) / m.num_output
            mi = mi - mi.sum(1, keepdim=True) / m.num_output
            re, im = bands[i][:, 0].unsqueeze(1), bands[i][:, 1].unsqueeze(1)
            outs.append(torch.stack([re * mr - im * mi, re * mi + im * mr], 2))  # B,K,2,BW,T
        return torch.cat(outs, 3)

core = Core(m).eval()
EXPORT_PATCH = True
x = torch.randn(1, (T - 1) * 160)
with torch.no_grad():
    spec = torch.stft(x, 640, 160, window=torch.hann_window(640), return_complex=True)
    ri = torch.stack([spec.real, spec.imag], 1)
    ref_spec = core(ri)
    tiger_mod.F = _FProxy()
    chk = core(ri); print('patched pool max diff', (chk - ref_spec).abs().max().item())
    torch.onnx.export(core, (ri,), out, input_names=['spec'], output_names=['sources'], opset_version=17, dynamo=False)
    # check: full model vs core + torch istft
    full = m(x[None])[0]
    est = torch.complex(ref_spec[0, :, 0], ref_spec[0, :, 1])
    wav = torch.istft(est, 640, 160, window=torch.hann_window(640), length=(T - 1) * 160)
    print('core vs full max abs diff', (wav - full).abs().max().item())
import onnxruntime as ort
s = ort.InferenceSession(out); y = s.run(None, {'spec': ri.numpy()})[0]
print('onnx vs torch max abs diff', np.abs(y - ref_spec.numpy()).max(), 'size MB', pathlib.Path(out).stat().st_size / 1e6)
