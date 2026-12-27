"""Clock-controlled tests for checked scale/skew latency samples."""

import unittest
from unittest.mock import patch

from tools.relational_scale_skew_timing import Timing, sample_queries


class ScaleSkewTimingTests(unittest.TestCase):
    def test_keeps_only_correct_timed_samples_in_summary(self):
        answers = iter(([(1,)], [(1,)], [(9,)], [(1,)]))
        with patch("tools.relational_scale_skew_timing.perf_counter_ns",
                   side_effect=[0, 5, 10, 30, 40, 140, 150, 190]):
            result = sample_queries(lambda: next(answers), [(1,)], Timing(3, 1), ValueError)
        self.assertEqual(result["status"], "failed")
        self.assertEqual(result["latencies_ns"], [20, 40])
        self.assertEqual(result["failures"][0]["episode"], "sample")
        self.assertEqual(result["failures"][0]["ordinal"], 2)
        self.assertEqual(result["failures"][0]["elapsed_ns"], 100)
        self.assertEqual(result["p50_ns"], 20)
        self.assertEqual(result["p95_ns"], 40)
        self.assertEqual(result["p99_ns"], 40)
        self.assertIsNone(result["queries_per_second"])

    def test_preserves_query_errors_separately_from_successful_latency(self):
        def failed():
            raise ValueError("budget refused")

        result = sample_queries(failed, [], Timing(1, 0), ValueError)
        self.assertEqual(result["latencies_ns"], [])
        self.assertEqual(result["failures"][0]["error"]["message"], "budget refused")
        self.assertIsNone(result["p99_ns"])

    def test_reports_serial_query_throughput_from_successful_intervals(self):
        with patch("tools.relational_scale_skew_timing.perf_counter_ns",
                   side_effect=[0, 20_000_000, 30_000_000, 50_000_000]):
            result = sample_queries(lambda: [(1,)], [(1,)], Timing(2, 0), ValueError)
        self.assertEqual(result["status"], "pass")
        self.assertEqual(result["queries_per_second"], 50.0)
