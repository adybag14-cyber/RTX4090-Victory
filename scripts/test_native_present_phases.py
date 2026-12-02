import tempfile
import unittest
from pathlib import Path

from native_present_phases import HEADER, report, split_gap


def row(number, returned, frame, path, guest, enqueue, consume, host, dxgi):
    return dict(zip(HEADER.split(","), map(str, (number, returned, frame, path, guest, enqueue, consume, host, dxgi, 0))))


class PresentPhases(unittest.TestCase):
    def setUp(self):
        self.previous = row(20, 1000, 58, "direct", 960, -1, -1, 970, 980)

    def test_before_queue_prep_driver_and_overlapping_queued_frames(self):
        this = row(21, 1230, 59, "queued", 1030, 1040, 1130, 1140, 1210)
        self.assertEqual(split_gap(20, 1000, 1230, self.previous, this), {
            "before_guest_entry": 30, "guest_to_enqueue": 10, "queue_residence": 90,
            "worker_to_host": 10, "host_preparation": 70, "dxgi_present": 20})
        this.update(guest_qpc="890", enqueue_qpc="900", consume_qpc="1015")
        parts = split_gap(20, 1000, 1230, self.previous, this)
        self.assertEqual((parts["before_guest_entry"], parts["guest_to_enqueue"], parts["queue_residence"]), (0, 0, 15))
        self.assertEqual(sum(parts.values()), 230)

    def test_direct_missing_failed_or_reordered_frame_and_clock(self):
        this = row(21, 1200, 59, "direct", 1040, -1, -1, 1050, 1120)
        self.assertEqual(split_gap(20, 1000, 1200, self.previous, this), {
            "before_guest_entry": 40, "guest_to_host": 10, "host_preparation": 70, "dxgi_present": 80})
        for changed in (None, this | {"guest_qpc": "-1"}, this | {"consume_qpc": "1055"},
                        this | {"host_qpc": "1030"}, this | {"title_frame": "61"},
                        this | {"title_frame": "57"}, this | {"path": "host", "title_frame": "0"}):
            self.assertEqual(split_gap(20, 1000, 1200, self.previous, changed), {"unknown": 200})

    def test_missing_native_return_and_incomplete_tail(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            native, side = root / "native.csv", root / "phases.csv"
            native.write_text("present,qpc_ticks\n1,300\n3,700\n4,750\n5,780\n6,")
            side.write_text(HEADER+"\n#qpc_frequency,10000000\n1,300,2,direct,15,-1,-1,20,100,0\n"
                            "3,700,4,direct,430,-1,-1,640,680,0\n4,750,5,direct,710,-1,-1,720,730,0\n")
            result = report(native, side)
            self.assertIsNone(result["footer"])
            self.assertEqual(result["qpc_frequency"], 10_000_000)
            self.assertEqual(report(native, side, begin=710, end=780)["largest_gaps"][0]["duration_ticks"], 30)
            with self.assertRaisesRegex(ValueError, "outside the native trace"):
                report(native, side, begin=710, end=800)
            self.assertEqual(result["native_ids_missing_before_last"], 1)
            self.assertEqual(result["unknown_complete_gaps"], 1)
            self.assertEqual(result["complete_gaps_in_window"], 2)
            self.assertEqual(sum(result["phase_ticks_in_window"].values()), 80)
            self.assertEqual(result["phase_ticks_in_window"]["unknown"], 30)
            single = report(native, side, count=1)
            self.assertEqual(single["phase_ticks_in_window"], result["phase_ticks_in_window"])
            window = report(native, side, begin=710, end=780)
            self.assertEqual(window["phase_ticks_in_window"], {"unknown": 30})
            self.assertEqual([v["duration_ticks"] for v in result["largest_gaps"]], [50, 30])
            side.write_text(side.read_text()+"#end,5,1\n")
            self.assertTrue(report(native, side)["footer"]["native_sample_lost"])
            side.write_text(side.read_text().replace("4,750", "4,749"))
            with self.assertRaisesRegex(ValueError, "timestamps disagree"):
                report(native, side)


if __name__ == "__main__":
    unittest.main()
