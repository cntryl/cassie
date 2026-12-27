"""Counter accounting tests for the local Linux pgwire diagnostic."""

from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from tools.pgwire_dispatch_diagnose import switch_delta, thread_switches


class ThreadSwitchTests(unittest.TestCase):
    def test_sums_deltas_over_the_same_thread_identities(self):
        before = {(10, 100): (3, 2), (11, 104): (9, 1)}
        after = {(10, 100): (5, 2), (11, 104): (12, 3)}
        self.assertEqual(switch_delta(before, after), (5, 2))

    def test_rejects_a_replaced_worker_with_a_reused_thread_id(self):
        with self.assertRaisesRegex(ValueError, "thread identities"):
            switch_delta({(10, 100): (3, 2)}, {(10, 102): (4, 5)})

    def test_rejects_counter_rollback_even_when_another_worker_increases(self):
        before = {(10, 100): (3, 2), (11, 104): (9, 1)}
        after = {(10, 100): (2, 2), (11, 104): (50, 2)}
        with self.assertRaisesRegex(ValueError, "went backwards"):
            switch_delta(before, after)

    def test_reads_both_linux_status_counters_and_thread_starttime(self):
        with TemporaryDirectory() as directory:
            thread = Path(directory) / "101"
            thread.mkdir()
            fields = ["S", *["0"] * 18, "338"]
            (thread / "stat").write_text(f"101 (name with ) parens) {' '.join(fields)}\n")
            (thread / "status").write_text(
                "Name:\tworker\nvoluntary_ctxt_switches:\t25\n"
                "nonvoluntary_ctxt_switches:\t4\n"
            )
            self.assertEqual(thread_switches(Path(directory)), {(101, 338): (25, 4)})
