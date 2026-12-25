"""Shared definitions for the word-boundary refiner.

Everything here has a twin in `src-tauri/src/meetings/commands/align.rs` (features, text
ids, seed estimates, decoding). Change both together; `evaluate.py --check-rust`
compares them on real audio.
"""
from __future__ import annotations

from functools import lru_cache
import math

import numpy as np

SR = 16_000
HOP = 160  # 10 ms frames
WIN = 400  # 25 ms analysis window
NFFT = 512
NMEL = 64
FMIN, FMAX = 20.0, 7600.0
T = 256  # frames per model window (2.56 s); the estimate sits at frame T // 2
CENTER = T // 2
CHARS = 20  # characters kept per context word
CTX = 4  # context words: two left of the boundary, two right
VOCAB = 31  # 0 pad, 1 "no word", 2-27 a-z, 28 apostrophe, 29 digit, 30 other
EPS = 1e-6


@lru_cache(maxsize=1)
def mel_filters() -> np.ndarray:
    """(NMEL, NFFT//2+1) triangular filters on the HTK mel scale, area-normalised."""
    def hz_to_mel(f):
        return 2595.0 * math.log10(1.0 + f / 700.0)

    def mel_to_hz(m):
        return 700.0 * (10.0 ** (m / 2595.0) - 1.0)

    lo, hi = hz_to_mel(FMIN), hz_to_mel(FMAX)
    pts = [mel_to_hz(lo + (hi - lo) * i / (NMEL + 1)) for i in range(NMEL + 2)]
    bins = NFFT // 2 + 1
    fb = np.zeros((NMEL, bins), dtype=np.float64)
    for m in range(NMEL):
        left, centre, right = pts[m], pts[m + 1], pts[m + 2]
        for k in range(bins):
            f = k * SR / NFFT
            if left < f < right:
                fb[m, k] = (f - left) / (centre - left) if f <= centre else (right - f) / (right - centre)
        fb[m] *= 2.0 / (right - left)
    return fb.astype(np.float32)


@lru_cache(maxsize=1)
def hann() -> np.ndarray:
    n = np.arange(WIN, dtype=np.float64)
    return (0.5 - 0.5 * np.cos(2.0 * math.pi * n / WIN)).astype(np.float32)


def frame_starts(first_frame_sample: int, frames: int) -> np.ndarray:
    """Sample index of each analysis window: frame t is centred on first + t*HOP."""
    return first_frame_sample + np.arange(frames) * HOP - WIN // 2


def log_mel_np(pcm: np.ndarray, center_sample: int) -> np.ndarray:
    """(T, NMEL) log-mel window whose frame CENTER is centred on `center_sample`.

    Samples outside `pcm` are zero. Mirrors `log_mel_window` in align.rs."""
    first = center_sample - CENTER * HOP
    starts = frame_starts(first, T)
    lo = starts[0]
    hi = starts[-1] + WIN
    buf = np.zeros(hi - lo, dtype=np.float32)
    a, b = max(lo, 0), min(hi, len(pcm))
    if b > a:
        buf[a - lo:b - lo] = pcm[a:b]
    idx = (starts - lo)[:, None] + np.arange(WIN)[None, :]
    frames = buf[idx] * _HANN[None, :]
    spec = np.fft.rfft(frames, n=NFFT, axis=1)
    power = (spec.real ** 2 + spec.imag ** 2).astype(np.float32)
    return np.log(power @ _MEL_FILTERS_T + EPS).astype(np.float32)


_HANN = hann()
_MEL_FILTERS_T = mel_filters().T


def char_id(c: str) -> int:
    if "a" <= c <= "z":
        return 2 + ord(c) - ord("a")
    if c in "'’":
        return 28
    if "0" <= c <= "9":
        return 29
    return 30


def word_ids(word: str | None) -> list[int]:
    """CHARS ids for one context word; None marks 'no word' (turn edge)."""
    if word is None:
        return [1] + [0] * (CHARS - 1)
    clean = [c for c in word.lower() if c.isalnum() or c in "'’"]
    if not clean:  # punctuation-only token: still a word slot
        clean = ["-"]
    ids = [char_id(c) for c in clean[:CHARS]]
    return ids + [0] * (CHARS - len(ids))


def context_ids(words: list[str], k: int) -> list[int]:
    """Context for boundary k (between words[k-1] and words[k]) inside one turn."""
    out: list[int] = []
    for j in (k - 2, k - 1, k, k + 1):
        out += word_ids(words[j] if 0 <= j < len(words) else None)
    return out


def seed_estimates(words: list[str], start: float, end: float) -> list[tuple[float, float]]:
    """Proportional-by-characters estimates; mirrors `seeds()` in align.rs."""
    weights = [len(w) + 1 for w in words]
    total = sum(weights)
    at = start
    out = []
    for i, w in enumerate(weights):
        e = end if i + 1 == len(words) else at + (end - start) * w / total
        out.append((at, e))
        at = e
    return out
