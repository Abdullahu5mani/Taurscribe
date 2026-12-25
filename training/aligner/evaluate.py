#!/usr/bin/env python3
"""Measure word-boundary error on held-out speakers (LibriSpeech test-clean/test-other).

Turns are simulated with a fixed seed the way they arrive in the app (a span of
words with ASR-segment edges), so every method sees the same turns.

    python evaluate.py --data DATA/test_clean --model refiner.onnx [--limit 500]
    python evaluate.py --data DATA/test_clean --manifest turns.jsonl   # input for the Rust eval

Reported per method: mean and median absolute error (ms) over all word starts and
ends, and the share within 20/50/100 ms of the MFA reference.
"""
from __future__ import annotations

import argparse
import json
import math
import subprocess
import tempfile
import time
from pathlib import Path

import numpy as np

from common import SR, seed_estimates
from data import Store, simulate_turn


def turns(store: Store, seed: int = 2026, limit: int | None = None):
    rng = np.random.default_rng(seed)
    order = rng.permutation(len(store))[:limit]
    for u in order:
        texts, starts, ends = store.words(int(u))
        dur = len(store.pcm(int(u))) / SR
        a, b, ts, te = simulate_turn(rng, starts, ends, dur)
        yield int(u), ts, te, texts[a:b], list(zip(starts[a:b], ends[a:b]))


def long_store(src: Path, seconds: float) -> Path:
    """A store whose utterances are about `seconds` long: consecutive utterances of
    one chapter joined back to back, like long single-speaker turns in a meeting."""
    out = src.parent / f"{src.name}_long{int(seconds)}"
    if (out / "meta.json").exists():
        return out
    store = Store(src)
    order = sorted(range(len(store)), key=lambda u: store.ids[u])
    out.mkdir(parents=True, exist_ok=True)
    utts, words, texts, ids, cur = [], [], [], [], []
    offset = 0
    with open(out / "audio.i16", "wb") as audio:
        def flush():
            nonlocal offset
            n, k = 0, len(utts)
            for u in cur:
                texts_u, st, en = store.words(u)
                for t, a, b in zip(texts_u, st, en):
                    words.append((k, n / SR + a, n / SR + b)); texts.append(t)
                pcm = np.asarray(store.pcm(u))
                audio.write(pcm.tobytes()); n += len(pcm)
            utts.append((offset, n)); ids.append(store.ids[cur[0]] + f"+{len(cur)}"); offset += n
        for u in order:
            if cur and store.ids[cur[0]].rsplit("-", 1)[0] != store.ids[u].rsplit("-", 1)[0]:
                # Keep trailing/short chapter speech instead of discarding it.
                flush(); cur = []
            cur.append(u)
            if sum(int(store.utts[x][1]) for x in cur) >= seconds * SR:
                flush(); cur = []
        if cur:
            flush()
    np.save(out / "utts.npy", np.array(utts, dtype=np.int64))
    np.save(out / "words.npy", np.array(words, dtype=np.float32))
    (out / "words.txt").write_text("\n".join(texts) + "\n")
    (out / "ids.txt").write_text("\n".join(ids) + "\n")
    (out / "meta.json").write_text(json.dumps({"from": str(src), "seconds": seconds, "utterances": len(utts)}))
    return out


def whole_turns(store: Store, seed: int = 2026, limit: int | None = None):
    rng = np.random.default_rng(seed)
    for u in range(len(store))[:limit]:
        texts, starts, ends = store.words(u)
        ts = max(0.0, starts[0] + rng.uniform(-0.35, 0.1))
        te = ends[-1] + rng.uniform(-0.1, 0.4)
        yield u, ts, te, texts, list(zip(starts, ends))


def summarize(errs: list[float]) -> dict:
    e = np.abs(np.array(errs)) * 1000
    return {"n": int(len(e)), "mean_ms": round(float(e.mean()), 1), "median_ms": round(float(np.median(e)), 1),
            "within_20ms": round(float((e <= 20).mean()), 3), "within_50ms": round(float((e <= 50).mean()), 3),
            "within_100ms": round(float((e <= 100).mean()), 3)}


def _ms_half_away(seconds: float) -> int:
    """Match Rust `f64::round` (half away from zero) on a non-negative span."""
    return int(math.floor(seconds * 1000.0 + 0.5))


def check_rust(manifest: str) -> None:
    """Compare `seed_estimates` to the app's `seeds()` via aligner_eval --dump.

    Reads the manifest this script already wrote and does not change its spans.
    """
    repo = Path(__file__).resolve().parents[2]
    with tempfile.TemporaryDirectory() as temp:
        dump = Path(temp) / "words.jsonl"
        cmd = [
            "cargo", "run", "--quiet", "--manifest-path", str(repo / "src-tauri" / "Cargo.toml"),
            "--example", "aligner_eval", "--", manifest, "--seeds-only", "--dump", str(dump),
        ]
        subprocess.run(cmd, check=True, cwd=repo)
        dumped: dict[str, list] = {}
        for line in dump.read_text().splitlines():
            row = json.loads(line)
            dumped.setdefault(row["turn"], []).append(row["est"])
    for line in Path(manifest).read_text().splitlines():
        turn = json.loads(line)
        python_spans = [
            [_ms_half_away(start), _ms_half_away(end)]
            for start, end in seed_estimates(turn["words"], turn["start"], turn["end"])
        ]
        rust_spans = dumped.get(turn["id"], [])
        if python_spans != rust_spans:
            raise SystemExit(f"seed span mismatch on {turn['id']}: python {python_spans} rust {rust_spans}")
    print("check-rust: seed spans match")


def errors(pred, ref):
    out = []
    for (ps, pe, *_), (rs, re_) in zip(pred, ref):
        out += [ps - rs, pe - re_]
    return out


def source(store: Store, a):
    return whole_turns(store, limit=a.limit) if a.long else turns(store, limit=a.limit)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", required=True)
    ap.add_argument("--model", help=".onnx or .pt")
    ap.add_argument("--limit", type=int)
    ap.add_argument("--manifest", help="write turns as JSON lines for the Rust evaluator and exit")
    ap.add_argument("--check-rust", action="store_true",
                    help="after writing --manifest, compare seed_estimates to the app's seeds(); does not change spans")
    ap.add_argument("--no-coarse", action="store_true")
    ap.add_argument("--passes", type=int, default=3)
    ap.add_argument("--json", help="write the summary here")
    ap.add_argument("--long", type=float, help="evaluate turns of about this many seconds instead")
    a = ap.parse_args()
    if a.check_rust and not a.manifest:
        ap.error("--check-rust compares the manifest this script writes; pass --manifest")
    if a.long:
        a.data = str(long_store(Path(a.data), a.long))
    store = Store(a.data)

    if a.manifest:
        audio = str((Path(a.data) / "audio.i16").resolve())
        with open(a.manifest, "w") as f:
            for u, ts, te, words, ref in source(store, a):
                off, n, uid = int(store.utts[u][0]), int(store.utts[u][1]), store.ids[u]
                f.write(json.dumps({"id": uid, "audio": audio, "offset": off, "samples": n, "start": ts,
                                    "end": te, "words": words, "ref": [[float(s), float(e)] for s, e in ref]}) + "\n")
        print("wrote", a.manifest)
        if a.check_rust:
            check_rust(a.manifest)
        return

    from refine import OnnxModel, TorchModel, refine_turn
    model = None
    if a.model:
        model = OnnxModel(a.model) if a.model.endswith(".onnx") else TorchModel(a.model)
    res = {"estimate": [], "refined": []}
    by_len = {}
    n_turns = n_fallback = n_ref_words = n_words = 0
    t0 = time.time()
    for u, ts, te, words, ref in source(store, a):
        est = seed_estimates(words, ts, te)
        e_est = errors(est, ref)
        res["estimate"] += e_est
        n_turns += 1
        if model is None:
            continue
        pcm = store.pcm(u).astype(np.float32) / 32768
        out = refine_turn(model, pcm, ts, te, words, coarse=not a.no_coarse, passes=a.passes)
        if out is None:
            n_fallback += 1
            out = [(s, e, False) for s, e in est]
        e_ref = errors(out, ref)
        res["refined"] += e_ref
        n_words += len(out)
        n_ref_words += sum(1 for o in out if o[2])
        bucket = ">=60s" if te - ts >= 60 else "<5s" if te - ts < 5 else ("5-15s" if te - ts < 15 else ">=15s")
        by_len.setdefault(bucket, {"estimate": [], "refined": []})
        by_len[bucket]["estimate"] += e_est
        by_len[bucket]["refined"] += e_ref
    summary = {"data": a.data, "turns": n_turns, "fallback_turns": n_fallback,
               "refined_word_share": round(n_ref_words / max(n_words, 1), 3),
               "seconds": round(time.time() - t0, 1),
               **{k: summarize(v) for k, v in res.items() if v},
               "by_turn_length": {b: {k: summarize(v) for k, v in d.items()} for b, d in sorted(by_len.items())}}
    print(json.dumps(summary, indent=1))
    if a.json:
        Path(a.json).write_text(json.dumps(summary, indent=1))


if __name__ == "__main__":
    main()
