#!/usr/bin/env python3
"""Train the boundary refiner.

    python train.py --train DATA/train --valid DATA/dev_clean --out runs/v1 --steps 120000

Log-mel features and waveform augmentation (gain, noise, band limit, reverb) run on
the GPU; CPU workers only cut windows. Checkpoints: <out>/last.pt and best.pt (by
validation start/end error).
"""
from __future__ import annotations

import argparse
import json
import math
import time
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F
from torch.utils.data import DataLoader, IterableDataset

from common import HOP, NFFT, SR, T, WIN, hann, mel_filters
from data import Sampler, Store
from model import Refiner, n_params


class Windows(IterableDataset):
    def __init__(self, path, batch, seed):
        self.path, self.batch, self.seed = path, batch, seed

    def __iter__(self):
        info = torch.utils.data.get_worker_info()
        wid = info.id if info else 0
        sampler = Sampler(Store(self.path), seed=self.seed * 1000 + wid)
        while True:
            yield tuple(torch.from_numpy(x) for x in sampler.batch(self.batch))


class Frontend(torch.nn.Module):
    """Waveform window (B, SPAN) -> log-mel (B, T, NMEL); matches common.log_mel_np."""

    def __init__(self):
        super().__init__()
        self.register_buffer("win", torch.from_numpy(hann()))
        self.register_buffer("fb", torch.from_numpy(mel_filters()).T.contiguous())

    def forward(self, wav):
        frames = wav.unfold(1, WIN, HOP) * self.win  # (B, T, WIN)
        spec = torch.fft.rfft(frames, n=NFFT, dim=2)
        power = spec.real.square() + spec.imag.square()
        return torch.log(power @ self.fb + 1e-6)


def augment(wav: torch.Tensor, g: torch.Generator) -> torch.Tensor:
    b, n = wav.shape
    dev = wav.device
    r = lambda *s: torch.rand(*s, device=dev, generator=g)
    # Band limit (phone / codec-like) on 25% of windows.
    spec = torch.fft.rfft(wav, dim=1)
    freqs = torch.fft.rfftfreq(n, 1 / SR).to(dev)
    cutoff = torch.where(r(b) < 0.25, 3400 + 3000 * r(b), torch.full((b,), 1e9, device=dev))
    lowcut = torch.where(r(b) < 0.25, 80 + 220 * r(b), torch.zeros(b, device=dev))
    keep = (freqs[None] <= cutoff[:, None]) & (freqs[None] >= lowcut[:, None])
    spec = spec * keep
    # Reverb on 30%: exponentially decaying noise impulse response (RT60 0.15-0.8 s).
    rev = r(b) < 0.3
    if rev.any():
        L = 8000
        t = torch.arange(L, device=dev) / SR
        rt = 0.15 + 0.65 * r(b, 1)
        ir = torch.randn(b, L, device=dev, generator=g) * torch.exp(-6.9 * t[None] / rt)
        ir[:, 0] = 1.0
        ir = ir / ir.norm(dim=1, keepdim=True)
        irf = torch.fft.rfft(ir, n=n + L, dim=1)
        wet = torch.fft.irfft(torch.fft.rfft(torch.fft.irfft(spec, n=n, dim=1), n=n + L, dim=1) * irf, n=n + L, dim=1)[:, :n]
        dry = torch.fft.irfft(spec, n=n, dim=1)
        out = torch.where(rev[:, None], wet, dry)
    else:
        out = torch.fft.irfft(spec, n=n, dim=1)
    # Additive noise on 60%: white / pink / brown at 0-40 dB SNR.
    sig = out.square().mean(dim=1, keepdim=True).clamp_min(1e-8)
    white = torch.randn(b, n, device=dev, generator=g)
    nf = torch.fft.rfft(white, dim=1)
    tilt = torch.floor(r(b) * 3)  # 0 white, 1 pink, 2 brown
    shape = (freqs[None].clamp_min(20.0) / 1000.0) ** (-0.5 * tilt[:, None])
    noise = torch.fft.irfft(nf * shape, n=n, dim=1)
    noise = noise / noise.square().mean(dim=1, keepdim=True).sqrt().clamp_min(1e-8)
    snr = 40 * r(b, 1)
    level = torch.sqrt(sig / 10 ** (snr / 10))
    out = out + torch.where(r(b, 1) < 0.6, level, torch.zeros_like(level)) * noise
    # Gain -30..+6 dB, then a tiny noise floor so digital silence is not a cue.
    out = out * 10 ** ((-30 + 36 * r(b, 1)) / 20)
    return out + 1e-5 * torch.randn(b, n, device=dev, generator=g)


def soft_targets(idx: torch.Tensor, sigma: float = 1.5) -> torch.Tensor:
    """(B,) frame index or T (not in window) -> (B, T+1) distribution."""
    pos = torch.arange(T + 1, device=idx.device)[None].float()
    g = torch.exp(-0.5 * ((pos - idx[:, None].float()) / sigma) ** 2)
    g[:, T] = 0
    g = torch.where((idx == T)[:, None], F.one_hot(idx, T + 1).float(), g)
    return g / g.sum(dim=1, keepdim=True)


def loss_fn(model, front, batch, g=None, aug=True):
    wav, ctx, end_t, start_t, speech = batch
    if aug:
        wav = augment(wav, g)
    mel = front(wav)
    end_lp, start_lp, sp = model(mel, ctx)
    l_end = -(soft_targets(end_t) * end_lp).sum(1).mean()
    l_start = -(soft_targets(start_t) * start_lp).sum(1).mean()
    known = speech >= 0
    l_sp = F.binary_cross_entropy_with_logits(sp[known], speech[known]) if known.any() else sp.sum() * 0
    stats = {}
    with torch.no_grad():
        for name, lp, tgt in (("end", end_lp, end_t), ("start", start_lp, start_t)):
            pred = lp.argmax(1)
            inwin = tgt < T
            stats[f"{name}_null_acc"] = ((pred == T) == (tgt == T)).float().mean().item()
            if inwin.any():
                err = (pred[inwin] - tgt[inwin]).abs().float() * 10  # ms
                err = torch.where(pred[inwin] == T, torch.full_like(err, 1000.0), err)
                stats[f"{name}_mae_ms"] = err.mean().item()
                stats[f"{name}_50ms"] = (err <= 50).float().mean().item()
    return l_end + l_start + 0.3 * l_sp, stats


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--train", required=True)
    ap.add_argument("--valid", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--steps", type=int, default=120_000)
    ap.add_argument("--batch", type=int, default=256)
    ap.add_argument("--lr", type=float, default=2e-3)
    ap.add_argument("--workers", type=int, default=6)
    ap.add_argument("--channels", type=int, default=96)
    ap.add_argument("--eval-every", type=int, default=2000)
    ap.add_argument("--resume", action="store_true")
    a = ap.parse_args()
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    dev = torch.device("cuda" if torch.cuda.is_available() else ("mps" if torch.backends.mps.is_available() else "cpu"))
    torch.manual_seed(0)
    model = Refiner(c=a.channels).to(dev)
    front = Frontend().to(dev)
    print(f"{n_params(model)} params on {dev}", flush=True)
    opt = torch.optim.AdamW(model.parameters(), lr=a.lr, weight_decay=0.01)
    warm = 2000
    sched = torch.optim.lr_scheduler.LambdaLR(
        opt, lambda s: min(1.0, (s + 1) / warm) * 0.5 * (1 + math.cos(math.pi * min(s, a.steps) / a.steps)))
    step, best = 0, float("inf")
    if a.resume and (out / "last.pt").exists():
        ck = torch.load(out / "last.pt", map_location=dev)
        model.load_state_dict(ck["model"]); opt.load_state_dict(ck["opt"]); sched.load_state_dict(ck["sched"])
        step, best = ck["step"], ck["best"]
        print("resumed at", step, flush=True)

    # A fixed validation set: dev_clean speakers never appear in training.
    vs = Sampler(Store(a.valid), seed=12345, augment_fill=False)
    vbatches = [tuple(torch.from_numpy(x) for x in vs.batch(256)) for _ in range(16)]
    g = torch.Generator(device=dev)
    g.manual_seed(1)
    gv = torch.Generator(device=dev)

    loader = DataLoader(Windows(a.train, a.batch, seed=step + 7), batch_size=None, num_workers=a.workers,
                        persistent_workers=a.workers > 0, prefetch_factor=4 if a.workers else None, pin_memory=True)
    t0 = time.time()
    run = {}
    for batch in loader:
        if step >= a.steps:
            break
        model.train()
        batch = tuple(x.to(dev, non_blocking=True) for x in batch)
        loss, stats = loss_fn(model, front, batch, g)
        opt.zero_grad(set_to_none=True)
        loss.backward()
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        opt.step(); sched.step(); step += 1
        for k, v in {"loss": loss.item(), **stats}.items():
            run[k] = run.get(k, 0.0) * 0.98 + v * 0.02 if k in run else v
        if step % 200 == 0:
            print(f"step {step}/{a.steps} " + " ".join(f"{k}={v:.3f}" for k, v in run.items())
                  + f" lr={sched.get_last_lr()[0]:.2e} {(time.time() - t0) / step:.3f}s/step", flush=True)
        if step % a.eval_every == 0 or step == a.steps:
            model.eval()
            agg = {}
            with torch.no_grad():
                for i, vb in enumerate(vbatches):
                    gv.manual_seed(i)
                    vl, vst = loss_fn(model, front, tuple(x.to(dev) for x in vb), gv, aug=(i % 2 == 1))
                    for k, v in {"loss": vl.item(), **vst}.items():
                        agg[k] = agg.get(k, 0.0) + v / len(vbatches)
            score = agg.get("end_mae_ms", 0) + agg.get("start_mae_ms", 0)
            print(f"eval step {step} " + " ".join(f"{k}={v:.3f}" for k, v in agg.items()), flush=True)
            ck = {"model": model.state_dict(), "opt": opt.state_dict(), "sched": sched.state_dict(), "step": step,
                  "best": min(best, score), "channels": a.channels}
            torch.save(ck, out / "last.pt")
            if score < best:
                best = score
                torch.save({"model": model.state_dict(), "step": step, "channels": a.channels, "eval": agg}, out / "best.pt")
                (out / "best.json").write_text(json.dumps({"step": step, **agg}, indent=1))
    print("done", flush=True)


if __name__ == "__main__":
    main()
