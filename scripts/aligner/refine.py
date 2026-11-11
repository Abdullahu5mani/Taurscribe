"""Turn-level refinement with the boundary model; the reference for align.rs.

1. Coarse: the speech head, run over the whole turn, turns the proportional-by-
   characters estimate into a proportional-by-speech one (pauses get no words).
2. Fine: one window per boundary (turn start, between words, turn end), centred
   on the current estimate. Each window scores where word k-1 ends and word k starts.
3. Decode: a monotonic Viterbi pass over all starts/ends of the turn picks the
   best ordered set of boundaries (words never overlap, never leave the turn).
   In turns over 10 s the first pass mixes five windows per boundary (up to 2.56 s
   either side).
4. Steps 2-3 run twice more, with one window centred on the previous result.
"""
from __future__ import annotations

import numpy as np

from common import CENTER, CHARS, CTX, HOP, SR, T, context_ids, log_mel_np, seed_estimates

MIN_WORD = 2  # frames
BAND = 600  # frames either side of a window centre a boundary may move in decoding
FLOOR = 0.05  # speech weight of a silent frame in the coarse stage
NONE_CTX = ([1] + [0] * (CHARS - 1)) * CTX
# The first pass scores each boundary with five windows (centre and +-1.28 s, +-2.56 s)
# so estimates seconds off in a long turn still reach their boundary; later passes
# use one window centred on the previous result.
FIRST_OFFSETS = (-2 * T // 2, -T // 2, 0, T // 2, 2 * T // 2)
PASSES = 3
SHORT_TURN = 1000  # frames; shorter turns start close enough for one window


class OnnxModel:
    def __init__(self, path: str):
        import onnxruntime as ort
        so = ort.SessionOptions()
        so.intra_op_num_threads = 4
        self.sess = ort.InferenceSession(path, so, providers=["CPUExecutionProvider"])

    def __call__(self, mel: np.ndarray, ctx: np.ndarray):
        e, s, sp = self.sess.run(None, {"mel": mel.astype(np.float32), "ctx": ctx.astype(np.int64)})
        return e, s, sp


class TorchModel:
    def __init__(self, ckpt: str):
        import torch
        from model import Refiner
        ck = torch.load(ckpt, map_location="cpu")
        self.m = Refiner(c=ck.get("channels", 96))
        self.m.load_state_dict(ck["model"])
        self.m.eval()
        self.torch = torch

    def __call__(self, mel, ctx):
        with self.torch.no_grad():
            e, s, sp = self.m(self.torch.from_numpy(mel), self.torch.from_numpy(ctx))
        return e.numpy(), s.numpy(), sp.numpy()


def run_windows(model, pcm, s0, centres, ctxs, batch=64):
    """centres: grid frames; returns end_lp, start_lp (n, T+1), speech logits (n, T)."""
    outs = [[], [], []]
    for i in range(0, len(centres), batch):
        cs = centres[i:i + batch]
        mel = np.stack([log_mel_np(pcm, s0 + c * HOP) for c in cs])
        ctx = np.array(ctxs[i:i + batch], dtype=np.int64)
        for o, r in zip(outs, model(mel, ctx)):
            o.append(r)
    return tuple(np.concatenate(o) for o in outs)


def speech_estimates(model, pcm, s0, F, words, start_ests):
    """Re-time the character estimates so silences (by the speech head) get no characters."""
    centres = list(range(CENTER, F + CENTER, T)) or [CENTER]
    _, _, sp = run_windows(model, pcm, s0, centres, [NONE_CTX] * len(centres))
    prob = 1 / (1 + np.exp(-sp.reshape(-1)[: F + 1]))
    if len(prob) < F + 1:
        prob = np.pad(prob, (0, F + 1 - len(prob)), constant_values=FLOOR)
    w = FLOOR + prob[:F]
    cum = np.concatenate([[0.0], np.cumsum(w)])
    cum /= cum[-1]
    # start_ests are proportional fractions of the turn: char fraction -> speech time.
    return [float(np.interp(q, cum, np.arange(F + 1))) for q in start_ests]


def window_scores(lp, centre, lo, hi, F):
    """Score of each grid frame in [lo, hi] from one window's log-probs (T+1)."""
    g = np.arange(lo, hi + 1)
    t = g - centre + CENTER
    inside = (t >= 0) & (t < T)
    first = centre - CENTER
    overlap = max(0, min(F, first + T - 1) - max(0, first) + 1)
    n_out = max(1, F + 1 - overlap)
    out = np.full(len(g), lp[T] - np.log(n_out), dtype=np.float64)
    out[inside] = lp[t[inside]]
    return out


def decode(scores, bands, gaps):
    """Monotonic Viterbi. scores[j] over grid frames bands[j]=(lo,hi); x_j >= x_{j-1} + gaps[j]."""
    best = [scores[0].copy()]
    back = [None]
    for j in range(1, len(scores)):
        lo, hi = bands[j]
        plo, phi = bands[j - 1]
        prev = best[-1]
        pm = np.maximum.accumulate(prev)
        # argmax of prefix
        arg = np.maximum.accumulate(np.where(prev >= pm, np.arange(len(prev)), 0))
        g = np.arange(lo, hi + 1) - gaps[j]  # latest allowed previous frame
        idx = np.clip(g - plo, -1, len(prev) - 1)
        ok = idx >= 0
        val = np.full(len(g), -np.inf)
        val[ok] = pm[idx[ok]]
        bp = np.full(len(g), -1, dtype=np.int64)
        bp[ok] = arg[idx[ok]]
        best.append(scores[j] + val)
        back.append(bp)
    j = len(scores) - 1
    if not np.isfinite(best[j]).any():
        return None
    i = int(np.argmax(best[j]))
    path = [0] * len(scores)
    while True:
        path[j] = bands[j][0] + i
        if j == 0:
            break
        i = int(back[j][i])
        j -= 1
    return path


def fine_pass(model, pcm, s0, F, words, centres, offsets=(0,)):
    """centres: grid frame per boundary k = 0..n. Each boundary is scored by windows at
    centre + offset (a mixture); returns per-word (s, e) frames and null probs."""
    n = len(words)
    ctxs = [context_ids(words, k) for k in range(n + 1)]
    wc = [min(max(c + o, 0), F) for c in centres for o in offsets]
    end_lp, start_lp, _ = run_windows(model, pcm, s0, wc, [x for x in ctxs for _ in offsets])
    m = len(offsets)
    scores, bands, gaps = [], [], []
    for i in range(n):
        for which, k, lps in (("s", i, start_lp), ("e", i + 1, end_lp)):
            c = centres[k]
            lo, hi = max(0, c - BAND - max(offsets)), min(F, c + BAND + max(offsets))
            if hi < lo:
                lo, hi = min(max(0, c), F), min(max(0, c), F)
            mix = np.stack([window_scores(lps[k * m + j], wc[k * m + j], lo, hi, F) for j in range(m)])
            top = mix.max(axis=0)
            scores.append(top + np.log(np.exp(mix - top).mean(axis=0)))
            bands.append((lo, hi))
            gaps.append(MIN_WORD if which == "e" else 0)
    path = decode(scores, bands, gaps)
    nulls = (np.exp(start_lp[m // 2::m][:n, T]), np.exp(end_lp[m // 2::m][1:, T]))
    return path, nulls


def refine_turn(model, pcm, ts, te, words, coarse=True, passes=PASSES, first_offsets=FIRST_OFFSETS):
    """pcm: float32 16 kHz of the recording; ts/te: turn edges in seconds.
    Returns [(start_s, end_s, refined)] or None (keep estimates)."""
    n = len(words)
    if n == 0:
        return []
    s0 = int(round(ts * SR))
    F = int((round(te * SR) - s0) // HOP)
    if F < MIN_WORD * n:
        return None
    est = seed_estimates(words, ts, te)
    fr = [(e[0] - ts) / (te - ts) for e in est]
    if coarse:
        starts = speech_estimates(model, pcm, s0, F, words, fr)
    else:
        starts = [q * F for q in fr]
    centres = [int(round(x)) for x in starts] + [F]
    centres[0] = 0
    path = None
    for p in range(passes):
        got, got_nulls = fine_pass(model, pcm, s0, F, words, centres, first_offsets if p == 0 and F > SHORT_TURN else (0,))
        if got is None:
            break
        path, nulls = got, got_nulls
        centres = [path[0]] + [int(round((path[2 * k - 1] + path[2 * k]) / 2)) for k in range(1, n)] + [path[-1]]
    if path is None:
        return None
    out = []
    for i in range(n):
        s, e = path[2 * i], path[2 * i + 1]
        refined = bool(nulls[0][i] < 0.5 and nulls[1][i] < 0.5)
        out.append(((s0 + s * HOP) / SR, (s0 + e * HOP) / SR, refined))
    return out
