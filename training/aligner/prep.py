#!/usr/bin/env python3
"""Turn LibriSpeech + MFA word alignments into a compact training/eval store.

Source: Hugging Face `gilkeyio/librispeech-alignments` (LibriSpeech audio, CC BY 4.0,
with Lugosch's Montreal Forced Aligner alignments, Zenodo 2619474, CC BY 4.0).

    python prep.py --out DATA/test_clean --split test_clean
    python prep.py --out DATA/train --split train_clean_100 --split train_other_500:0-24

A split may name a shard range (`train_other_500:0-24` = shards 0..24). Shards are
downloaded to --cache (kept, so reruns are offline) and written as:
    audio.i16    all utterances' 16 kHz mono int16 PCM, back to back
    utts.npy     (n, 2) int64: sample offset, sample count
    words.npy    (m, 3) float32: utterance index, start s, end s
    words.txt    one word per line (same order as words.npy)
    ids.txt      utterance ids
"""
from __future__ import annotations

import argparse
import io
import json
import urllib.request
from pathlib import Path

import numpy as np
import pyarrow.parquet as pq
import soundfile as sf

REPO = "https://huggingface.co/datasets/gilkeyio/librispeech-alignments/resolve/main/data"
SHARDS = {"dev_clean": 1, "dev_other": 1, "test_clean": 1, "test_other": 1,
          "train_clean_100": 14, "train_clean_360": 49, "train_other_500": 66}


def shard_files(spec: str) -> list[str]:
    name, _, rng = spec.partition(":")
    n = SHARDS[name]
    lo, hi = (0, n - 1) if not rng else map(int, rng.split("-"))
    return [f"{name}-{i:05d}-of-{n:05d}.parquet" for i in range(lo, min(hi, n - 1) + 1)]


def fetch(fname: str, cache: Path) -> Path:
    path = cache / fname
    if not path.exists():
        tmp = path.with_suffix(".part")
        print("download", fname, flush=True)
        urllib.request.urlretrieve(f"{REPO}/{fname}", tmp)
        tmp.rename(path)
    return path


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--split", action="append", required=True)
    ap.add_argument("--cache", default=None, help="parquet cache (default: <out>/../parquet)")
    a = ap.parse_args()
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    cache = Path(a.cache) if a.cache else out.parent / "parquet"
    cache.mkdir(parents=True, exist_ok=True)

    utts, words, texts, ids = [], [], [], []
    offset = 0
    skipped = 0
    with open(out / "audio.i16", "wb") as audio:
        for spec in a.split:
            for fname in shard_files(spec):
                pf = pq.ParquetFile(fetch(fname, cache))
                for rg in range(pf.metadata.num_row_groups):
                    for row in pf.read_row_group(rg, columns=["id", "audio", "words"]).to_pylist():
                        pcm, sr = sf.read(io.BytesIO(row["audio"]["bytes"]), dtype="int16")
                        ws = [w for w in row["words"] if w["word"] and w["end"] > w["start"]]
                        if sr != 16_000 or pcm.ndim != 1 or not ws:
                            skipped += 1
                            continue
                        u = len(utts)
                        utts.append((offset, len(pcm)))
                        ids.append(row["id"])
                        for w in ws:
                            words.append((u, w["start"], w["end"]))
                            texts.append(w["word"])
                        audio.write(pcm.tobytes())
                        offset += len(pcm)
                print(f"{fname}: {len(utts)} utterances, {offset / 16_000 / 3600:.1f} h", flush=True)
    np.save(out / "utts.npy", np.array(utts, dtype=np.int64))
    np.save(out / "words.npy", np.array(words, dtype=np.float32))
    (out / "words.txt").write_text("\n".join(texts) + "\n")
    (out / "ids.txt").write_text("\n".join(ids) + "\n")
    (out / "meta.json").write_text(json.dumps({"splits": a.split, "utterances": len(utts), "words": len(words),
                                               "hours": offset / 16_000 / 3600, "skipped": skipped}, indent=1))
    print("done", out, flush=True)


if __name__ == "__main__":
    main()
