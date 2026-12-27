"""Deterministic controls for the controlled projection plan-cache probe."""

from itertools import chain, repeat
from unittest import TestCase
from unittest.mock import Mock

from tools.parity import plan_cache_qualification as probe


class PlanCacheQualificationTests(TestCase):
    def test_cycles_check_exact_reads_and_separate_writer_operations(self):
        reader = Mock()
        writer = Mock()
        reader.fetchall.return_value = [(1, "user-000001")]
        writer.fetchall.return_value = [(2, "active")]

        report = probe.run_cycles(reader, writer, (probe.queries()[0],), 1)

        self.assertTrue(report["pass"])
        cycles = report["cycles"]
        self.assertEqual([cycle["action"] for cycle in cycles], ["idle", "commit", "rollback"])
        self.assertEqual([read["position"] for read in cycles[0]["reads"]], [1, 2, 3])
        self.assertEqual(cycles[0]["writer_ms"], {})
        self.assertEqual(set(cycles[1]["writer_ms"]), {"begin", "insert", "commit"})
        self.assertEqual(set(cycles[2]["writer_ms"]), {"begin", "insert", "rollback"})
        self.assertEqual(cycles[1]["reads"][0]["rows"], [(1, "user-000001")])

    def test_preserves_an_exact_answer_mismatch_and_fails_the_run(self):
        reader = Mock()
        writer = Mock()
        expected = [(1, "user-000001")]
        wrong = [(2, "user-000001")]
        reader.fetchall.side_effect = chain(repeat(expected, 3), [wrong], repeat(expected))
        writer.fetchall.return_value = [(2, "active")]

        report = probe.run_cycles(reader, writer, (probe.queries()[0],), 1)

        self.assertFalse(report["pass"])
        failed = report["cycles"][0]
        self.assertEqual(failed["status"], "read_failure")
        self.assertIn("column 1", failed["reads"][0]["difference"])
        self.assertEqual(failed["reads"][0]["rows"], wrong)
