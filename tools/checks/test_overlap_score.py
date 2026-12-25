"""Exact overlap-score fixture. No model, audio, or AMI corpus."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "training/separation"))

from score_ami_overlap import PAD_MS, norm, ref_in_span, score_region


class OverlapScoreTests(unittest.TestCase):
    def test_swapped_speakers_and_padded_span_stay_exact(self):
        # Attributed errors count a wrong speaker. Any-speaker takes the best
        # permutation, so the swap costs nothing there. A later shared scorer
        # has to keep both numbers.
        reference = {"A": ["hello", "world"], "B": ["yes"]}
        swapped = {"A": ["yes"], "B": ["hello", "world"]}
        self.assertEqual(score_region(reference, swapped), (4, 0))
        self.assertEqual(score_region(reference, {"A": ["hello", "world"], "B": ["yes"]}), (0, 0))
        self.assertEqual(score_region({"A": norm("it is fine")}, {"A": norm("Um, it's fine.")}), (0, 0))

        # AMI scoring keeps a 250 ms pad on each side of a detected overlap.
        self.assertEqual(PAD_MS, 250)
        region_start, region_end = 1000, 2000
        words = {"A": [(1000, 1200, "hello"), (5000, 5200, "later")]}
        self.assertEqual(
            ref_in_span(words, region_start - PAD_MS, region_end + PAD_MS),
            {"A": ["hello"]},
        )


if __name__ == "__main__":
    unittest.main()
