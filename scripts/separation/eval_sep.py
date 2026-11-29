"""SI-SDRi + RTF for separators on the mix sets; writes separated WAVs for ASR.
usage: eval_sep.py <name> [<name>...]   names: tiger, tiger-small, tiger-tiny, seal-small, sepformer,
  onnx:<path> (SepFormer-style 8 kHz), tigeronnx:<path>, sealonnx:<path>. Env: SUBSET, WIN, OVERLAP_S, NORM, TAG"""
import os, sys, json, time, pathlib, numpy as np, soundfile as sf, torch
torch.set_num_threads(4)
ROOT = pathlib.Path(os.environ.get('SEPARATION_ROOT', '/Volumes/ExternalSSD/TaurscribeData/separation'))
sys.path[:0] = [str(ROOT / 'dl/tigermin'), str(ROOT / 'dl/seal')]

def si_sdri_mean_centered(est, ref):
    """Mean-centered SI-SDRi. Not the example's no-mean `si_sdr_no_mean`."""
    est = est - est.mean(); ref = ref - ref.mean()
    a = (est @ ref) / (ref @ ref + 1e-12); t = a * ref; n = est - t
    return 10 * np.log10((t @ t + 1e-12) / (n @ n + 1e-12))

def load(name):
    if name in ('tiger', 'tiger-small', 'tiger-tiny'):
        from look2hear.models.tiger import TIGER
        from safetensors.torch import load_file
        repo = {'tiger': 'TIGER-speech', 'tiger-small': 'TIGER-speech-small', 'tiger-tiny': 'TIGER-speech-tiny'}[name]
        cfg = json.load(open(ROOT / f'dl/hf/{repo}/config.json'))
        m = TIGER(**cfg); m.load_state_dict(load_file(ROOT / f'dl/hf/{repo}/model.safetensors')); m.eval()
        return lambda x: m(torch.from_numpy(x)[None, None])[0].detach().numpy()
    if name == 'seal-small':
        from omegaconf import OmegaConf
        from safetensors.torch import load_file
        from seal.models.seal import SEAL
        net = OmegaConf.to_container(OmegaConf.load(ROOT / 'dl/seal/checkpoints/e266_config_historical.yaml').network_config)
        net['paired_initialization'] = net.pop('paired_m0_initialization'); net['architecture_version'] = 'seal_v1'
        m = SEAL(**net); r = m.load_state_dict(load_file(ROOT / 'dl/seal_small_state.safetensors'), strict=True); m.eval()
        def run(x):
            out = m(torch.from_numpy(x)[None])
            if isinstance(out, dict): out = out.get('estimates', out.get('sources', next(iter(out.values()))))
            if isinstance(out, (tuple, list)): out = out[0]
            return out[0].detach().numpy()
        return run
    if name.startswith('sealonnx:'):
        import onnxruntime as ort
        so = ort.SessionOptions(); so.intra_op_num_threads = 4
        sess = ort.InferenceSession(name.split(':', 1)[1], so)
        N, H, L = 512, 256, 64000; win = (0.5 - 0.5 * np.cos(2 * np.pi * np.arange(N) / N)).astype(np.float32)
        def run(x):
            n = len(x); xp = np.pad(x, (0, L - n)) if n < L else x[:L]
            pad = np.pad(xp, (N // 2, N // 2), mode='reflect')
            frames = np.lib.stride_tricks.sliding_window_view(pad, N)[::H] * win
            spec = np.fft.rfft(frames, axis=1)  # T, F
            ri = np.stack([spec.real, spec.imag])[None].astype(np.float32)
            y = sess.run(None, {'spec': ri})[0][0]  # K,2,T,F
            outs = []
            for k in range(2):
                fr = np.fft.irfft(y[k, 0] + 1j * y[k, 1], n=N, axis=1) * win
                Lo = N + H * (fr.shape[0] - 1); o = np.zeros(Lo); ws = np.zeros(Lo)
                for t in range(fr.shape[0]): o[t*H:t*H+N] += fr[t]; ws[t*H:t*H+N] += win ** 2
                o = o / np.maximum(ws, 1e-8); outs.append(o[N // 2: N // 2 + len(xp)][:n])
            return np.stack(outs).astype(np.float32)
        return run
    if name.startswith('tigeronnx:'):
        import onnxruntime as ort
        so = ort.SessionOptions(); so.intra_op_num_threads = 4
        sess = ort.InferenceSession(name.split(':', 1)[1], so)
        N, H = 640, 160; win = (0.5 - 0.5 * np.cos(2 * np.pi * np.arange(N) / N)).astype(np.float32)
        def run(x):
            n = len(x); xp = np.pad(x, (0, WIN - n)) if n < WIN else x
            pad = np.pad(xp, (N // 2, N // 2), mode='reflect')
            frames = np.lib.stride_tricks.sliding_window_view(pad, N)[::H] * win
            spec = np.fft.rfft(frames, axis=1).T  # F, T
            ri = np.stack([spec.real, spec.imag])[None].astype(np.float32)
            y = sess.run(None, {'spec': ri})[0][0]  # K,2,F,T
            outs = []
            for k in range(2):
                fr = np.fft.irfft((y[k, 0] + 1j * y[k, 1]).T, n=N, axis=1) * win
                L = N + H * (fr.shape[0] - 1); o = np.zeros(L); ws = np.zeros(L)
                for t in range(fr.shape[0]): o[t*H:t*H+N] += fr[t]; ws[t*H:t*H+N] += win ** 2
                o = o / np.maximum(ws, 1e-8); outs.append(o[N // 2: N // 2 + len(xp)][:n])
            return np.stack(outs).astype(np.float32)
        return run
    if name == 'sepformer' or name.startswith('onnx:'):
        import onnxruntime as ort, scipy.signal as ss
        path = ROOT.parent / 'models/voice-separation/sepformer_int8.onnx' if name == 'sepformer' else name[5:]
        so = ort.SessionOptions(); so.intra_op_num_threads = 4
        s = ort.InferenceSession(str(path), so)
        def run(x):
            lo = ss.resample_poly(x, 1, 2).astype(np.float32)
            y = s.run(None, {s.get_inputs()[0].name: lo[None]})[0][0]  # T,2
            return np.stack([ss.resample_poly(y[:len(lo), k], 2, 1)[:len(x)] for k in range(2)]).astype(np.float32)
        return run
    raise SystemExit(name)

import os
WIN = int(os.environ.get('WIN', '63840')); HOP = WIN - int(float(os.environ.get('OVERLAP_S', '1')) * 16000)  # ~4 s windows; 1 s overlap by default
NORM = os.environ.get('NORM') == '1'
def chunked(sep, x):
    if len(x) <= WIN: return sep(x)
    out = np.zeros((2, len(x)), np.float32); wsum = np.zeros(len(x), np.float32)
    prev = None; start = 0
    while True:
        end = min(start + WIN, len(x)); seg = x[start:end]
        if len(seg) < WIN: seg_start = len(x) - WIN; seg = x[seg_start:end]
        else: seg_start = start
        y = sep(seg)[:, :len(seg)]
        ov = (prev[1] - seg_start) if prev is not None else 0
        if ov > 0:
            a = out[:, seg_start:seg_start + ov] / np.maximum(wsum[seg_start:seg_start + ov], 1e-6)
            if NORM:
                c = lambda u, v: (u @ v) / (np.linalg.norm(u) * np.linalg.norm(v) + 1e-8)
                keep = c(a[0], y[0, :ov]) + c(a[1], y[1, :ov]); swap = c(a[0], y[1, :ov]) + c(a[1], y[0, :ov])
            else:
                keep = (a[0] @ y[0, :ov] + a[1] @ y[1, :ov]); swap = (a[0] @ y[1, :ov] + a[1] @ y[0, :ov])
            if swap > keep: y = y[::-1]
        w = np.ones(len(seg), np.float32)
        if ov > 0: w[:ov] = np.linspace(0, 1, ov)
        if end < len(x): fade = min(WIN - HOP, len(seg)); w[-fade:] *= np.linspace(1, 0, fade)
        out[:, seg_start:end] += y * w; wsum[seg_start:end] += w
        prev = (seg_start, end)
        if end >= len(x): break
        start += HOP
    return out / np.maximum(wsum, 1e-6)

for name in sys.argv[1:]:
    raw = load(name); sep = (lambda f: (lambda x: chunked(f, x)))(raw); rows = []
    with torch.inference_mode():
        sep(np.zeros(16000, np.float32))
        for setname in ('clean', 'rev'):
            import os
            for d in [d for d in sorted((ROOT / 'mixes' / setname).iterdir()) if d.is_dir()][:int(os.environ.get('SUBSET', '1000'))]:
                mix, _ = sf.read(d / 'mix.wav', dtype='float32'); s1, _ = sf.read(d / 's1.wav', dtype='float32'); s2, _ = sf.read(d / 's2.wav', dtype='float32')
                t = time.perf_counter(); est = sep(mix); dt = time.perf_counter() - t
                est = est[:, :len(mix)]
                if est.shape[1] < len(mix): est = np.pad(est, ((0, 0), (0, len(mix) - est.shape[1])))
                p0 = si_sdri_mean_centered(est[0], s1) + si_sdri_mean_centered(est[1], s2); p1 = si_sdri_mean_centered(est[1], s1) + si_sdri_mean_centered(est[0], s2)
                if p1 > p0: est = est[::-1]
                base = (si_sdri_mean_centered(mix, s1) + si_sdri_mean_centered(mix, s2)) / 2
                rows.append(dict(set=setname, id=d.name, sisdri=float(max(p0, p1) / 2 - base), rtf=float(dt / (len(mix) / 16000))))
                out = ROOT / 'out' / (name.replace('/', '_').replace(':', '_') + os.environ.get('TAG', '')) / setname / d.name; out.mkdir(parents=True, exist_ok=True)
                peak = np.abs(est).max() + 1e-9; g = min(1.0, 0.95 * np.abs(mix).max() / peak) if peak > 0 else 1
                for k in range(2): sf.write(out / f'est{k+1}.wav', est[k] * g, 16000, subtype='FLOAT')
    for setname in ('clean', 'rev'):
        r = [x for x in rows if x['set'] == setname]
        print(f"{name:14s} {setname:5s} SI-SDRi mean-centered {np.mean([x['sisdri'] for x in r]):6.2f} dB  RTF {np.mean([x['rtf'] for x in r]):.3f}")
    json.dump(rows, open(ROOT / 'out' / f"{name.replace('/', '_').replace(':', '_')}_sep.json", 'w'))
