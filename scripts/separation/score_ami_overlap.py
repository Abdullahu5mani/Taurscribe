"""Score the overlap-aware meeting path against AMI word-level references.

Input: one `ami_overlap_eval` JSONL per meeting (named <meeting>.jsonl) and the
AMI manual annotations (words/<meeting>.<agent>.words.xml). Only the detected
two-speaker overlaps are scored, each over the span the app transcribes
(overlap +- 250 ms); reference words count when their midpoint is in the span.

Systems compared on the same spans:
  today      ASR on the mixture, all words given to the speaker who owns that
             moment after tidying (what the meeting transcript holds now).
  separated  the two separated, voiceprint-assigned streams. Regions the path
             skips (unclear or no voiceprint) keep today's text. A stream quieter
             than the gate (dB relative to the mixture) is dropped.

Metrics (errors / reference words):
  attributed  words must be given to the right speaker (cpWER style; diarizer
              speakers are mapped to AMI speakers by talk-time overlap).
  any-speaker best speaker permutation per region (recognition only).

usage: python3 score_ami_overlap.py <ami_annotations_dir> <eval_dir> [meeting ...]
"""
import itertools
import json
import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

PAD_MS = 250
FILLERS = {"um", "uh", "mm", "hmm", "mmhmm", "uhhuh", "mhm", "ah", "er", "erm", "eh", "oh", "huh"}
GATES = [None, -30, -25, -20, -15, -10]
# Granite writes contractions out ("it is", "i am"); AMI keeps them. Expand both.
EXPAND = {"i'm": "i am", "it's": "it is", "that's": "that is", "there's": "there is", "what's": "what is",
          "let's": "let us", "he's": "he is", "she's": "she is", "we're": "we are", "you're": "you are",
          "they're": "they are", "i've": "i have", "we've": "we have", "you've": "you have", "i'll": "i will",
          "we'll": "we will", "you'll": "you will", "it'll": "it will", "i'd": "i would", "we'd": "we would",
          "don't": "do not", "doesn't": "does not", "didn't": "did not", "isn't": "is not", "aren't": "are not",
          "wasn't": "was not", "can't": "can not", "cannot": "can not", "won't": "will not", "wouldn't": "would not",
          "shouldn't": "should not", "couldn't": "could not", "haven't": "have not", "gonna": "going to",
          "wanna": "want to", "gotta": "got to", "okay": "ok", "1st": "first", "2nd": "second", "3rd": "third"}


def norm(text):
    words = []
    for w in text.lower().replace("-", "").split():
        w = re.sub(r"[^a-z0-9']", "", w).strip("'")
        if w and w not in FILLERS:
            words.extend(EXPAND.get(w, w).split())
    return words


def edits(ref, hyp):
    prev = list(range(len(hyp) + 1))
    for i, r in enumerate(ref, 1):
        cur = [i] + [0] * len(hyp)
        for j, h in enumerate(hyp, 1):
            cur[j] = min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (r != h))
        prev = cur
    return prev[-1]


def reference(ann, meeting):
    """{agent: [(start_ms, end_ms, word)]}, punctuation and cut-off words removed."""
    words = {}
    for path in sorted((ann / "words").glob(f"{meeting}.*.words.xml")):
        agent = path.name.split(".")[1]
        items = []
        for el in ET.parse(path).getroot():
            if not el.tag.endswith("w") or el.get("punc") or el.get("trunc") or not el.get("starttime"):
                continue
            s, e = float(el.get("starttime")) * 1000, float(el.get("endtime") or el.get("starttime")) * 1000
            for w in norm(el.text or ""):
                items.append((s, max(e, s), w))
        words[agent] = sorted(items)
    return words


def speaker_map(turns, ref):
    """Diarizer speaker -> AMI agent, greedy by shared talk time."""
    shared = {}
    for s, e, spk in turns:
        for agent, items in ref.items():
            t = sum(max(0, min(e, we) - max(s, ws)) for ws, we, _ in items)
            shared[(spk, agent)] = shared.get((spk, agent), 0) + t
    mapping, used = {}, set()
    for (spk, agent), t in sorted(shared.items(), key=lambda kv: -kv[1]):
        if t > 0 and spk not in mapping and agent not in used:
            mapping[spk] = agent
            used.add(agent)
    return mapping


def ref_in_span(ref, s, e):
    out = {}
    for agent, items in ref.items():
        ws = [w for ws_, we_, w in items if s <= (ws_ + we_) / 2 < e]
        if ws:
            out[agent] = ws
    return out


def score_region(ref_words, hyp):
    """(attributed errors, any-speaker errors). hyp: {agent or None: [words]}."""
    agents = set(ref_words) | set(hyp)
    attributed = sum(edits(ref_words.get(a, []), hyp.get(a, [])) for a in agents)
    refs, hyps = list(ref_words.values()), list(hyp.values())
    n = max(len(refs), len(hyps))
    refs += [[]] * (n - len(refs))
    hyps += [[]] * (n - len(hyps))
    anyspk = min(sum(edits(r, h) for r, h in zip(refs, perm)) for perm in itertools.permutations(hyps))
    return attributed, anyspk


def true_overlap_ms(ref, step=10):
    """Time (ms) at least two agents are inside a word, on a 10 ms grid."""
    active = {}
    for agent, items in ref.items():
        for s, e, _ in items:
            for t in range(int(s) // step, int(e) // step):
                active.setdefault(t, set()).add(agent)
    return {t for t, a in active.items() if len(a) >= 2}, step


def main():
    ann, evals = Path(sys.argv[1]), Path(sys.argv[2])
    meetings = sys.argv[3:] or sorted(p.stem for p in evals.glob("*.jsonl"))
    totals = {"ref": 0, "ref_true": 0, "today": [0, 0], "today_true": [0, 0]}
    for g in GATES:
        totals[("sep", g)] = [0, 0]
        totals[("sep_true", g)] = [0, 0]
    counts = {"regions": 0, "used": 0, "unclear": 0, "no_voiceprint": 0, "true_regions": 0,
              "assign_right": 0, "assign_wrong": 0, "assign_na": 0}
    det_ms = det_true_ms = ref_ov_ms = audio_s = 0
    all_words = 0
    path_s = 0.0
    rows = []
    for meeting in meetings:
        lines = [json.loads(l) for l in (evals / f"{meeting}.jsonl").read_text().splitlines()]
        head = lines[0]
        regions = [l for l in lines if l["kind"] == "region"]
        ref = reference(ann, meeting)
        all_words += sum(len(v) for v in ref.values())
        path_s += sum(l.get("overlap_path_s", 0.0) for l in lines if l["kind"] == "done")
        mapping = speaker_map(head["turns"], ref)
        grid, step = true_overlap_ms(ref)
        ref_ov_ms += len(grid) * step
        audio_s += head["audio_s"]
        m_ref = m_today = 0
        m_sep = 0
        for r in regions:
            s, e = r["start_ms"] - PAD_MS, r["end_ms"] + PAD_MS
            det_ms += r["end_ms"] - r["start_ms"]
            det_true_ms += sum(step for t in range(r["start_ms"] // step, r["end_ms"] // step) if t in grid)
            ref_words = ref_in_span(ref, s, e)
            n = sum(len(w) for w in ref_words.values())
            is_true = sum(1 for w in ref_words.values() if w) >= 2
            today = {mapping.get(r["owner"]): norm(r["mixture"])}
            a_today = score_region(ref_words, today)
            counts["regions"] += 1
            counts["true_regions"] += is_true
            if "lines" in r:
                counts["used"] += 1
                # Was each stream given to the right speaker? Compare with the swapped assignment.
                l0, l1 = r["lines"]
                a0, a1 = mapping.get(l0["speaker"]), mapping.get(l1["speaker"])
                if a0 in ref_words and a1 in ref_words and a0 != a1:
                    w0, w1 = norm(l0["text"]), norm(l1["text"])
                    keep = edits(ref_words[a0], w0) + edits(ref_words[a1], w1)
                    swap = edits(ref_words[a0], w1) + edits(ref_words[a1], w0)
                    counts["assign_right" if keep < swap else "assign_wrong" if swap < keep else "assign_na"] += 1
                else:
                    counts["assign_na"] += 1
            else:
                counts[r["skipped"] if r["skipped"] in counts else "unclear"] += 1
            totals["ref"] += n
            totals["today"][0] += a_today[0]
            totals["today"][1] += a_today[1]
            if is_true:
                totals["ref_true"] += n
                totals["today_true"][0] += a_today[0]
                totals["today_true"][1] += a_today[1]
            m_ref += n
            m_today += a_today[0]
            for g in GATES:
                if "lines" in r:
                    hyp = {}
                    for line in r["lines"]:
                        if g is not None and line["rel_db"] < g:
                            continue
                        hyp.setdefault(mapping.get(line["speaker"]), []).extend(norm(line["text"]))
                else:
                    hyp = today
                a = score_region(ref_words, hyp)
                totals[("sep", g)][0] += a[0]
                totals[("sep", g)][1] += a[1]
                if is_true:
                    totals[("sep_true", g)][0] += a[0]
                    totals[("sep_true", g)][1] += a[1]
                if g == -20:
                    m_sep += a[0]
        rows.append((meeting, head["audio_s"], len(regions), m_ref, m_today, m_sep))

    pct = lambda x, n: f"{100 * x / max(n, 1):5.1f}%"
    print(f"meetings={len(meetings)} audio_h={audio_s / 3600:.2f} reference overlap (>=2 talking) = {ref_ov_ms / 1000 / 60:.1f} min")
    print(f"detected regions={counts['regions']} ({det_ms / 1000 / 60:.1f} min); truly overlapped share of detected time = "
          f"{pct(det_true_ms, det_ms)}; share of reference overlap time detected = {pct(det_true_ms, ref_ov_ms)}")
    print(f"regions with >=2 reference speakers = {counts['true_regions']}; path used={counts['used']} "
          f"skipped unclear={counts['unclear']} no voiceprint={counts['no_voiceprint']}")
    print(f"stream assignment (where both region speakers map to reference speakers in the span): "
          f"right={counts['assign_right']} wrong={counts['assign_wrong']} tie/not checkable={counts['assign_na']}")
    print(f"\nreference words in detected spans: {totals['ref']} (in true two-speaker spans: {totals['ref_true']})")
    print(f"{'system':<26}{'attributed':>12}{'any-speaker':>13}   | true-overlap spans: {'attributed':>10}{'any-speaker':>13}")
    print(f"{'today (mixture, owner)':<26}{pct(totals['today'][0], totals['ref']):>12}{pct(totals['today'][1], totals['ref']):>13}   | "
          f"{'':20}{pct(totals['today_true'][0], totals['ref_true']):>10}{pct(totals['today_true'][1], totals['ref_true']):>13}")
    for g in GATES:
        name = "separated, no gate" if g is None else f"separated, gate {g} dB"
        t, tt = totals[("sep", g)], totals[("sep_true", g)]
        print(f"{name:<26}{pct(t[0], totals['ref']):>12}{pct(t[1], totals['ref']):>13}   | "
              f"{'':20}{pct(tt[0], totals['ref_true']):>10}{pct(tt[1], totals['ref_true']):>13}")
    removed = totals["today"][0] - totals[("sep", -20)][0]
    print(f"\nword errors removed (gate -20 dB): {removed} of {all_words} reference words in the meetings "
          f"= {pct(removed, all_words)}; overlap path run time {path_s:.0f} s "
          f"({100 * path_s / max(audio_s, 1):.2f}% of audio time)")
    print("\nper meeting (attributed WER over detected spans; separated at -20 dB gate):")
    for meeting, a_s, nreg, n, today, sep in rows:
        print(f"  {meeting:<9} {a_s / 60:5.1f} min  regions={nreg:4d}  ref_words={n:5d}  today={pct(today, n)}  separated={pct(sep, n)}")


if __name__ == "__main__":
    main()
