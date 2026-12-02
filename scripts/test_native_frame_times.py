from itertools import combinations
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from native_frame_times import read_window, slowest_second, summarize


class FrameTimeTests(unittest.TestCase):
    def test_percentile_budget_and_isolated_stall(self):
        ticks = [n * 20 for n in range(100)] + [2980]
        result = summarize(ticks, 1000, 50)
        self.assertTrue(result["p99_meets_target"])
        self.assertEqual(result["p99_frame_ms"], 20)
        self.assertEqual(result["frames_over_budget"], 1)
        self.assertEqual(result["worst_frame"]["ms"], 1000)
        ticks.append(3981)
        self.assertFalse(summarize(ticks, 1000, 50)["p99_meets_target"])

    def test_slowest_second_includes_stalls_crossing_bucket_boundaries(self):
        for ticks in combinations(range(12), 5):
            for frequency in (1, 3, 5, 12):
                result = slowest_second(ticks, frequency)
                counts = [sum(start <= tick < start + frequency for tick in ticks)
                          for start in range(ticks[0], ticks[-1] - frequency + 1)]
                if not counts:
                    self.assertIsNone(result)
                else:
                    self.assertEqual(result["presents"], min(counts))
                    self.assertEqual(counts[result["start_qpc"] - ticks[0]], min(counts))

    def test_recording_coverage_and_missing_samples(self):
        with TemporaryDirectory() as folder:
            path = Path(folder, "presents.txt")
            path.write_text("present,qpc_ticks\n1,10\n3,30\n4,45\n5,50\n6,6", encoding="ascii")
            self.assertEqual(read_window(path, 29, 50), [30, 45, 50])
            with self.assertRaisesRegex(ValueError, "missing"):
                read_window(path, 10, 50)
            for start, end in ((9, 50), (30, 60)):
                with self.assertRaisesRegex(ValueError, "cover"):
                    read_window(path, start, end)
