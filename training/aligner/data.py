"""Training samples: simulate the app's transcript turns and boundary estimates.

A sample is one boundary k of one simulated turn: the window of audio centred on
an estimate of where word k-1 ends / word k starts, the four context words and
the reference (MFA) frame of both. Estimates are made the way the app makes them
(proportional to characters inside a turn whose edges come from an ASR segment),
plus the near-correct centres the second refinement pass sees.
"""
from __future__ import annotations

from pathlib import Path

import numpy as np

from common import CENTER, CHARS, CTX, HOP, SR, T, WIN, context_ids, seed_estimates

SPAN = (T - 1) * HOP + WIN  # samples behind one window


class Store:
    """A prep.py output directory, memory-mapped."""

    def __init__(self, path: str | Path):
        p = Path(path)
        self.audio = np.memmap(p / "audio.i16", dtype=np.int16, mode="r")
        self.utts = np.load(p / "utts.npy")
        w = np.load(p / "words.npy")
        # Words stay one byte blob (a list of 2 M str would cost each worker ~150 MB).
        blob = (p / "words.txt").read_bytes()
        self.blob = np.frombuffer(blob, dtype=np.uint8)
        nl = np.flatnonzero(self.blob == 10)[: len(w)]
        self.wbeg = np.concatenate([[0], nl[:-1] + 1]).astype(np.int64)
        self.wend = nl.astype(np.int64)
        self.ids = (p / "ids.txt").read_text().split("\n")[: len(self.utts)]
        u = w[:, 0].astype(np.int64)
        self.first = np.searchsorted(u, np.arange(len(self.utts) + 1))
        self.start = w[:, 1].astype(np.float32)
        self.end = w[:, 2].astype(np.float32)

    def text(self, i: int) -> str:
        return self.blob[self.wbeg[i]:self.wend[i]].tobytes().decode("utf-8")

    def __len__(self):
        return len(self.utts)

    def words(self, u: int):
        a, b = self.first[u], self.first[u + 1]
        texts = [self.text(i) for i in range(a, b)]
        return texts, self.start[a:b].astype(np.float64), self.end[a:b].astype(np.float64)

    def pcm(self, u: int) -> np.ndarray:
        off, n = self.utts[u]
        return self.audio[off:off + n]


def simulate_turn(rng: np.random.Generator, starts, ends, dur: float, max_words: int = 80, max_len: float = 40.0):
    """Choose a word span [a, b) and its turn edges as an ASR segment would give them."""
    n = len(starts)
    if rng.random() < 0.3:
        a, b = 0, n
    else:
        length = int(np.exp(rng.uniform(0, np.log(min(n, max_words) + 1))))
        length = max(1, min(length, n))
        a = int(rng.integers(0, n - length + 1))
        b = a + length
    while b - a > 1 and ends[b - 1] - starts[a] > max_len:
        b -= 1
    lead = rng.uniform(-1.0, 0.0) if rng.random() < 0.1 else rng.uniform(-0.35, 0.1)
    tail = rng.uniform(0.0, 1.0) if rng.random() < 0.1 else rng.uniform(-0.1, 0.4)
    ts = max(0.0, starts[a] + lead)
    ts = min(ts, ends[a] - 0.03)
    te = max(ends[b - 1] + tail, ts + 0.05)
    te = max(te, starts[b - 1] + 0.03)
    return a, b, ts, te


class Sampler:
    def __init__(self, store: Store, seed: int, augment_fill: bool = True):
        self.s = store
        self.rng = np.random.default_rng(seed)
        self.fill = augment_fill

    def one(self):
        rng = self.rng
        s = self.s
        u = int(rng.integers(len(s)))
        texts, starts, ends = s.words(u)
        pcm = s.pcm(u)
        dur = len(pcm) / SR
        a, b, ts, te = simulate_turn(rng, starts, ends, dur)
        words = texts[a:b]
        L = b - a
        # The app counts punctuation characters; LibriSpeech has none.
        counted = [w + ("," if rng.random() < 0.15 else "") for w in words]
        est = seed_estimates(counted, ts, te)
        k = int(rng.integers(0, L + 1))
        est_k = est[k][0] if k < L else est[L - 1][1]
        if k == 0:
            true_k = starts[a]
        elif k == L:
            true_k = ends[b - 1]
        else:
            true_k = 0.5 * (ends[a + k - 1] + starts[a + k])
        r = rng.random()
        if r < 0.5:
            centre = est_k
        elif r < 0.8:
            centre = true_k + rng.normal(0, 0.06)
        else:
            centre = true_k + rng.uniform(-0.7, 0.7)
        c = int(round(centre * SR))
        lo = c - CENTER * HOP - WIN // 2
        win = np.zeros(SPAN, dtype=np.float32)
        a0, b0 = max(lo, 0), min(lo + SPAN, len(pcm))
        if b0 > a0:
            win[a0 - lo:b0 - lo] = pcm[a0:b0] * (1 / 32768)
        speech = np.zeros(T, dtype=np.float32)
        ftimes = (c + (np.arange(T) - CENTER) * HOP) / SR
        inside = np.searchsorted(starts, ftimes, side="right") - 1
        ok = inside >= 0
        speech[ok] = (ftimes[ok] < ends[inside[ok]]).astype(np.float32)
        outside = (ftimes < 0) | (ftimes > dur)
        if self.fill and rng.random() < 0.5 and (lo < 0 or lo + SPAN > len(pcm)):
            # Turns sit inside longer recordings: put other speech beyond the utterance.
            other = s.pcm(int(rng.integers(len(s))))
            if len(other) >= SPAN:
                o = int(rng.integers(0, len(other) - SPAN + 1))
                filler = other[o:o + SPAN] * (1 / 32768) * rng.uniform(0.3, 1.5)
                if lo < 0:
                    win[: min(-lo, SPAN)] = filler[: min(-lo, SPAN)]
                if lo + SPAN > len(pcm):
                    cut = max(len(pcm) - lo, 0)
                    win[cut:] = filler[cut:]
                speech[outside] = -1  # unknown
        def frame(t):
            f = int(round((t * SR - c) / HOP)) + CENTER
            return f if 0 <= f < T else T
        end_t = frame(ends[a + k - 1]) if k > 0 else T
        start_t = frame(starts[a + k]) if k < L else T
        # Real transcripts have digits and accented letters; LibriSpeech spells numbers out.
        ctx_words = list(words)
        for j in range(max(0, k - 2), min(L, k + 2)):
            r2 = rng.random()
            if r2 < 0.02:
                ctx_words[j] = str(int(rng.integers(0, 10 ** int(rng.integers(1, 5)))))
            elif r2 < 0.03 and ctx_words[j]:
                q = int(rng.integers(len(ctx_words[j])))
                ctx_words[j] = ctx_words[j][:q] + "\u00e9" + ctx_words[j][q + 1:]
        ctx = np.array(context_ids(ctx_words, k), dtype=np.int64)
        return win, ctx, end_t, start_t, speech

    def batch(self, n: int):
        items = [self.one() for _ in range(n)]
        return (np.stack([i[0] for i in items]), np.stack([i[1] for i in items]),
                np.array([i[2] for i in items]), np.array([i[3] for i in items]),
                np.stack([i[4] for i in items]))


assert CTX * CHARS == 80
