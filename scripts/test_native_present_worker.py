import tempfile
import unittest
from pathlib import Path

import native_present_worker as worker
from native_present_phases import HEADER as PHASE_HEADER

class WorkerReportTests(unittest.TestCase):
    def setUp(self):
        directory=tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.dir=Path(directory.name)
        self.native=self.dir/"native.csv"; self.phase=self.dir/"phases.csv"; self.work=self.dir/"work.csv"
        self.native.write_text("present,qpc_ticks\n1,100\n2,150\n3,205\n",encoding="ascii")
        self.phase.write_text(PHASE_HEADER+"\n#qpc_frequency,1000\n1,100,11,queued,30,40,60,70,80,0\n2,150,12,queued,69,75,133,140,145,0\n3,205,13,queued,162,170,190,192,200,0\n#end,3,0\n",encoding="ascii")
    def rows(self,*rows):
        self.work.write_text(worker.HEADER+"\n#qpc_frequency,1000\n"+"".join(rows)+"#end,3,0\n",encoding="ascii")
    def row(self, marks, **kwargs):
        return marks+","+",".join(str(kwargs.get(k,0)) for k in worker.CATEGORIES)+"\n"
    def test_clips_queue_intervals_and_reports_uncovered_ticks(self):
        self.rows(self.row("2,150,12,100,75,133,ok",run_same=19,run_other_queue=14),
                  self.row("3,205,13,150,170,190,incomplete_history",park_memory=8,unknown=12))
        out=worker.report(self.native,self.phase,self.work)
        self.assertEqual(out["queued_intervals"],2)
        self.assertEqual(sum(out["worker_ticks"].values()),53)
        self.assertEqual(out["worker_ticks"]["unknown"],12)
        self.assertEqual(out["worst_queued_native_gaps"][0]["present"],3)
        trimmed=worker.report(self.native,self.phase,self.work,begin=100,end=150)
        self.assertEqual(trimmed["queue_residence_ticks"],33)
    def test_counts_distinguish_many_poll_deadlines_from_one_long_park(self):
        lines = [
            self.row("2,150,12,100,75,133,ok",park_untranslated=33).rstrip() + ",0,11,0,0,0,10,3",
            self.row("3,205,13,150,170,190,ok",park_memory=20).rstrip() + ",0,0,0,0,1,0,20",
        ]
        self.work.write_text(worker.HEADER_WITH_PARKS+"\n#qpc_frequency,1000\n"+"\n".join(lines)+"\n",encoding="ascii")
        out=worker.report(self.native,self.phase,self.work)
        self.assertEqual(out["queued_rows_with_park_counts"],2)
        self.assertEqual(out["observed_parks"]["park_untranslated_count"],11)
        self.assertEqual(out["observed_parks"]["park_timeouts"],10)
        self.assertEqual(out["observed_parks"]["longest_park_ticks"],20)
        self.assertEqual(out["worst_queued_native_gaps"][0]["observed_parks"]["park_memory_count"],1)
        # Historical duration-only files cannot determine the number of parks.
        self.rows(self.row("2,150,12,100,75,133,ok",park_untranslated=33))
        self.assertIsNone(worker.report(self.native,self.phase,self.work)["observed_parks"])
        self.work.write_text(worker.HEADER_WITH_PARKS+"\n#qpc_frequency,1000\n"+
                             lines[0].replace(",10,3",",12,3")+"\n",encoding="ascii")
        with self.assertRaises(ValueError):worker.report(self.native,self.phase,self.work)

    def test_missing_and_lost_rows_cannot_be_mislabeled(self):
        self.rows("3,205,13,150,170,190,missing_predecessor"+","*len(worker.CATEGORIES)+"\n")
        out=worker.report(self.native,self.phase,self.work)
        self.assertEqual(out["worker_ticks"]["unknown"],53)
        self.assertEqual(out["statuses"],{"missing_worker_row":1,"missing_predecessor":1})
    def test_rejects_different_present_or_inconsistent_row(self):
        for marks,duration in [("2,151,12,100,75,133,ok",33),("2,150,12,100,75,133,ok",35),("2,150,12,99,75,133,ok",33)]:
            self.rows(self.row(marks,run_same=duration))
            with self.assertRaises(ValueError):worker.report(self.native,self.phase,self.work)
    def test_direct_and_discontinuous_native_rows_are_not_worker_time(self):
        self.native.write_text("present,qpc_ticks\n1,100\n3,205\n",encoding="ascii")
        self.rows()
        out=worker.report(self.native,self.phase,self.work)
        self.assertEqual((out["queued_intervals"],out["missing_native_ids_before_last"],out["unjoinable_native_gaps_in_window"]),(0,1,1))
        self.native.write_text("present,qpc_ticks\n1,100\n2,150\n",encoding="ascii")
        self.phase.write_text(PHASE_HEADER+"\n#qpc_frequency,1000\n1,100,11,queued,30,40,60,70,80,0\n2,150,12,direct,110,-1,-1,130,145,0\n",encoding="ascii")
        self.assertEqual(worker.report(self.native,self.phase,self.work)["queue_residence_ticks"],0)

if __name__=="__main__":unittest.main()
