"""Export SEAL-small's core (mixture STFT -> source STFTs) to ONNX.
input spec [1, 2, T, 257] (re, im; torch.stft n_fft 512 hop 256 hann centred).
T is fixed by the trace (argv[2] samples, default 4 s) unless SEAL_DYNAMIC=1,
which makes T a dynamic axis and checks the export against PyTorch at several
lengths (1-15 s)."""
import sys, os, pathlib, torch, numpy as np
ROOT = pathlib.Path(os.environ.get('SEPARATION_ROOT', '/Volumes/ExternalSSD/TaurscribeData/separation')); sys.path.insert(0, str(ROOT / 'dl/seal'))
from omegaconf import OmegaConf
from safetensors.torch import load_file
from seal.models.seal import SEAL
net = OmegaConf.to_container(OmegaConf.load(ROOT / 'dl/seal/checkpoints/e266_config_historical.yaml').network_config)
net['paired_initialization'] = net.pop('paired_m0_initialization'); net['architecture_version'] = 'seal_v1'
m = SEAL(**net); m.load_state_dict(load_file(ROOT / 'dl/seal_small_state.safetensors'), strict=True); m.eval()
out, N = sys.argv[1], int(sys.argv[2]) if len(sys.argv) > 2 else 64000
class Core(torch.nn.Module):
    def __init__(s, m): super().__init__(); s.m = m
    def forward(s, mix_spec):
        m = s.m
        re, im = mix_spec[:, 0], mix_spec[:, 1]
        mag = torch.sqrt(re.square() + im.square() + 1e-12)
        f = torch.stack([mag, re, im], 1)
        f = m.erb.bm(f); f = m.sfe(f); f, enc = m.encoder(f); f, _ = m.separator(f, valid_time_mask=None)
        mf = m.erb.bs(m.decoder(f, enc))
        mf, _ = m.observation(mf, mix_spec, None)  # SEALCore.forward's extra stage
        _, aux = m.mask(mf, mix_spec, valid_time_mask=None)
        return aux['grouped_specs'][:, : m.num_sources]
core = Core(m).eval()
# Top-1 expert dispatch skips experts that get no tokens, and tracing bakes that
# skip in. Trace with real speech that sends tokens to every expert in every
# refinement step (checked with hooks), so the graph keeps all experts.
import glob, soundfile as sf
from seal.models.routing import DirectionGroupReadoutExpert
experts = [mod for mod in m.modules() if isinstance(mod, DirectionGroupReadoutExpert)]
calls = [0] * len(experts)
hooks = [e.register_forward_hook(lambda mod, i, o, k=k: calls.__setitem__(k, calls[k] + 1)) for k, e in enumerate(experts)]
def spec_of(x):
    spec = torch.stft(x, 512, 256, 512, window=torch.hann_window(512), center=True, return_complex=True)
    return torch.stack([spec.real.permute(0, 2, 1), spec.imag.permute(0, 2, 1)], 1)
x = None
mix_glob = os.environ.get('SEAL_TRACE_MIXES', str(ROOT / 'mixes/*/*/mix.wav'))
for f in sorted(glob.glob(mix_glob)):
    audio = torch.from_numpy(sf.read(f, dtype='float32')[0])
    for start in range(0, len(audio) - N + 1, N // 2):
        cand = audio[start:start + N][None]
        calls[:] = [0] * len(experts)
        with torch.no_grad(): core(spec_of(cand))
        if min(calls) == max(calls) and calls[0] > 0:
            x = cand; break
    if x is not None: break
assert x is not None, 'no trace input reaches every expert'
print('trace input', f, start, 'expert calls', calls)
for h in hooks: h.remove()
with torch.no_grad():
    spec = torch.stft(x, 512, 256, 512, window=torch.hann_window(512), center=True, return_complex=True)
    ri = torch.stack([spec.real.permute(0, 2, 1), spec.imag.permute(0, 2, 1)], 1)
    g = core(ri); print('grouped', g.shape, g.dtype)
    full = m(x)
    dynamic = os.environ.get('SEAL_DYNAMIC') == '1'
    axes = {'spec': {2: 'frames'}, 'sources': {3: 'frames'}} if dynamic else None
    torch.onnx.export(core, (ri,), out, input_names=['spec'], output_names=['sources'], opset_version=17,
                      dynamo=False, do_constant_folding=False, dynamic_axes=axes)
import onnxruntime as ort
sess = ort.InferenceSession(out)
y = sess.run(None, {'spec': ri.numpy()})[0]
print('onnx vs torch', np.abs(y - g.numpy()).max(), 'size', pathlib.Path(out).stat().st_size)
if dynamic:
    # Other lengths, from real speech: agreement in dB (signal over difference).
    audio = torch.from_numpy(sf.read(f, dtype='float32')[0])
    for seconds in (0.5, 1, 2, 3, 4, 6, 8, 10, 15):
        n = int(seconds * 16000)
        clip = torch.cat([audio, audio])[:n][None] if len(audio) < n else audio[:n][None]
        r = spec_of(clip)
        with torch.no_grad():
            want = core(r).numpy()
        got = sess.run(None, {'spec': r.numpy()})[0]
        db = 10 * np.log10(np.sum(want ** 2) / max(np.sum((got - want) ** 2), 1e-30))
        print(f'{seconds:5.1f}s frames={r.shape[2]:4d} shape_ok={got.shape == want.shape} agreement_db={db:.1f}')
