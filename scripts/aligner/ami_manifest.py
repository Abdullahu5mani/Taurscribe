#!/usr/bin/env python3
"""AMI meetings -> turns for `examples/aligner_eval.rs` (real meeting speech instead of audiobooks).

    python3 ami_manifest.py --ami /Volumes/ExternalSSD/TaurscribeData/separation/ami --out ami_test.jsonl

Audio: the Mix-Headset WAV of each meeting (16 kHz mono int16). Reference: AMI's word times (forced alignments
on the close-talk channels). A turn is one transcriber segment of one speaker: its edges are the transcriber's
start and end (as an ASR segment's would be), its text is the segment's words with punctuation attached to the
word before it (as in the app's transcripts, where the estimate counts it). A turn is skipped when a word has no
usable time. `group` says the turn length (<10s, 10-45s, >45s) and whether it overlaps other speech: "overlap"
when other speakers' words cover at least 10% of it (a short backchannel alone does not count).
With --merge-gap G, one speaker's consecutive segments less than G seconds apart become one turn, as the app's
own turns are longer than AMI's hand segments.
"""
from __future__ import annotations

import argparse
import json
import re
import struct
import xml.etree.ElementTree as ET
from pathlib import Path

NITE = "{http://nite.sourceforge.net/}"
TEST = [f"{g}{x}" for g in ("ES2004", "IS1009", "TS3003", "EN2002") for x in "abcd"]
MARGIN = 15.0  # seconds of audio either side of the turn handed to the refiner


def data_chunk(path: Path) -> tuple[int, int]:
    """Byte offset and length of a WAV's PCM data (16 kHz mono int16 checked)."""
    with open(path, "rb") as f:
        head = f.read(12)
        assert head[:4] == b"RIFF" and head[8:12] == b"WAVE", path
        while True:
            cid, size = struct.unpack("<4sI", f.read(8))
            if cid == b"fmt ":
                fmt = f.read(size)
                ch, rate, bits = struct.unpack("<HI", fmt[2:8]) + struct.unpack("<H", fmt[14:16])
                assert (ch, rate, bits) == (1, 16000, 16), (path, ch, rate, bits)
            elif cid == b"data":
                return f.tell(), size
            else:
                f.seek(size + (size & 1), 1)


def speaker_turns(ann: Path, mid: str):
    for wf in sorted((ann / "words").glob(f"{mid}.*.words.xml")):
        letter = wf.name.split(".")[1]
        els = list(ET.parse(wf).getroot())
        pos = {e.get(NITE + "id"): i for i, e in enumerate(els)}
        sf = ann / "segments" / f"{mid}.{letter}.segments.xml"
        if not sf.exists():
            continue
        for seg in ET.parse(sf).getroot().iter("segment"):
            child = seg.find(NITE + "child")
            ids = re.findall(r"id\(([^)]+)\)", child.get("href", "")) if child is not None else []
            if not ids or ids[0] not in pos or ids[-1] not in pos:
                continue
            ws = [e for e in els[pos[ids[0]]:pos[ids[-1]] + 1] if e.tag == "w" and (e.text or "").strip()]
            yield letter, float(seg.get("transcriber_start")), float(seg.get("transcriber_end")), ws


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--ami", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--meetings", default=",".join(TEST))
    ap.add_argument("--merge-gap", type=float, default=0.0)
    a = ap.parse_args()
    ann, n_skipped, counts = Path(a.ami) / "ann", 0, {}
    with open(a.out, "w") as out:
        for mid in a.meetings.split(","):
            wav = Path(a.ami) / "audio" / f"{mid}.wav"
            data_at, data_len = data_chunk(wav)
            total = data_len // 2
            turns, spoken = [], {}
            for letter, ts, te, ws in speaker_turns(ann, mid):
                words, ref, ok = [], [], True
                for w in ws:
                    tok = w.text.strip()
                    if w.get("punc") == "true":
                        if words:
                            words[-1] += tok
                        continue
                    try:
                        s, e = float(w.get("starttime")), float(w.get("endtime"))
                    except (TypeError, ValueError):
                        ok = False
                        break
                    if e < s:
                        ok = False
                        break
                    words.append(tok)
                    ref.append((s, e))
                    spoken.setdefault(letter, []).append((s, e))
                if not ok or not words:
                    n_skipped += ok is False
                    continue
                # The transcriber's edges, widened if a word's time falls outside them (a few do).
                ts, te = min(ts, ref[0][0]), max(te, ref[-1][1])
                prev = next((t for t in reversed(turns) if t[0] == letter), None)
                if prev is not None and a.merge_gap and ts - prev[2] < a.merge_gap and \
                        not any(t[0] != letter and t[1] < ts and t[2] > prev[2] for t in turns[turns.index(prev):]):
                    prev[2] = te; prev[3].extend(words); prev[4].extend(ref)
                else:
                    turns.append([letter, ts, te, words, ref])
            for letter, ts, te, words, ref in turns:
                lo, hi = ref[0][0], ref[-1][1]
                spans = sorted((max(s, lo), min(e, hi)) for other, sp in spoken.items() if other != letter
                               for s, e in sp if s < hi and e > lo)
                covered, at = 0.0, lo
                for s, e in spans:
                    s = max(s, at)
                    if e > s:
                        covered += e - s; at = e
                overlap = covered >= 0.1 * max(hi - lo, 1e-3)
                dur = te - ts
                length = "<10s" if dur < 10 else ("10-45s" if dur <= 45 else ">45s")
                group = f"{length} {'overlap' if overlap else 'single'}"
                counts[group] = counts.get(group, 0) + 1
                clip0 = max(0, int((ts - MARGIN) * 16000))
                clip1 = min(total, int((te + MARGIN) * 16000))
                base = clip0 / 16000
                out.write(json.dumps({
                    "id": f"{mid}.{letter}.{ts:.2f}", "audio": str(wav.resolve()), "offset": data_at // 2 + clip0,
                    "samples": clip1 - clip0, "start": ts - base, "end": te - base, "words": words,
                    "ref": [[s - base, e - base] for s, e in ref], "group": group, "overlap_share": round(covered / max(hi - lo, 1e-3), 3)}) + "\n")
    print(json.dumps({"turns": sum(counts.values()), "skipped_untimed": n_skipped, "groups": counts}, indent=1))


if __name__ == "__main__":
    main()
