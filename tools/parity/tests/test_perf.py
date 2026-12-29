from decimal import Decimal
import unittest
from unittest.mock import patch

from tools.parity.perf import assess, difference, geomean, percentiles, timed, trial
from tools.parity.workloads.model import Query, Workload


def run(pg_middle, pg_tail, cassie_middle, cassie_tail):
    return {"postgres": [pg_middle] * 94 + [pg_tail] * 6,
            "cassie": [cassie_middle] * 94 + [cassie_tail] * 6}


class FakeCursor:
    """Answers every request with one row and records how it was sent."""

    def __init__(self, log, engine, protocol):
        self.log, self.engine, self.protocol = log, engine, protocol

    def execute(self, query, **options):
        self.log.append((self.engine, self.protocol, options))

    def fetchall(self):
        return [(1,)]


class PerfTests(unittest.TestCase):
    def test_should_prepare_only_the_requests_of_the_prepared_protocol(self):
        # Arrange
        log = []
        query = Query("q", "SELECT 1", ((1,),))

        # Act
        for protocol in ("simple", "prepared"):
            timed(FakeCursor(log, "cassie", protocol), query, protocol)

        # Assert
        self.assertEqual(log, [("cassie", "simple", {}), ("cassie", "prepared", {"prepare": True})])

    def test_should_time_each_query_in_both_protocols_with_alternating_engines(self):
        # Arrange
        log = []
        cursors = {protocol: {engine: FakeCursor(log, engine, protocol) for engine in ("postgres", "cassie")}
                   for protocol in ("simple", "prepared")}
        workload = Workload("w", (), (Query("q", "SELECT 1", ((1,),)),))

        # Act
        with patch("tools.parity.perf.workloads", return_value=[workload]), \
                patch("tools.parity.perf.load"), patch("tools.parity.perf.use_schema"):
            samples = trial(cursors, ("postgres", "cassie"), 4)

        # Assert
        self.assertEqual(set(samples), {"simple", "prepared"})
        for protocol, queries in samples.items():
            self.assertEqual({engine: len(times) for engine, times in queries["q"].items()},
                             {"postgres": 4, "cassie": 4})
            sent = [engine for engine, sent_protocol, _ in log if sent_protocol == protocol]
            self.assertEqual(sent[:4], ["postgres", "cassie", "cassie", "postgres"])

    def test_should_report_the_geometric_mean_of_the_query_ratios(self):
        # Arrange
        verdict = assess([{"slow": run(1, 4, 4, 4), "fast": run(4, 8, 1, 8)}])

        # Act
        ratio = geomean(verdict)

        # Assert
        self.assertAlmostEqual(ratio["p50"], 1.0)
        self.assertAlmostEqual(ratio["p95"], 1.0)

    def test_should_use_median_and_nearest_rank_p95(self):
        # Arrange
        samples = list(range(1, 301))

        # Act
        result = percentiles(samples)

        # Assert
        self.assertEqual(result, {"p50": 150.5, "p95": 285})

    def test_should_require_both_percentiles_pooled_and_in_two_trials(self):
        # Arrange
        one_win = [run(3, 5, 2, 6), run(3, 5, 4, 4), run(3, 5, 2, 5)]
        two_wins = [run(3, 5, 2, 5), run(3, 5, 3, 5), run(3, 5, 2, 6)]

        # Act
        weak = assess([{"q": t} for t in one_win])["q"]
        strong = assess([{"q": t} for t in two_wins])["q"]

        # Assert
        self.assertEqual(weak["wins"], 1)
        self.assertFalse(weak["pass"])
        self.assertEqual(strong["wins"], 2)
        self.assertTrue(strong["pass"])

    def test_should_fail_a_slower_pooled_result_despite_two_trial_wins(self):
        # Arrange
        trials = [run(2, 4, 1, 3), run(2, 4, 2, 4), run(2, 4, 5, 5)]

        # Act
        result = assess([{"q": t} for t in trials])["q"]

        # Assert
        self.assertEqual(result["wins"], 2)
        self.assertFalse(result["pass"])

    def test_should_accept_numeric_sums_of_integer_cents_but_not_other_type_drift(self):
        # Arrange
        expected = ((1, 250),)

        # Act
        numeric_sum = difference([(1, Decimal(250))], expected)
        text_value = difference([(1, "250")], expected)
        missing_row = difference([], expected)

        # Assert
        self.assertIsNone(numeric_sum)
        self.assertEqual(text_value, "row 1, column 2: expected 250, got '250'")
        self.assertEqual(missing_row, "expected 1 rows, got 0")


if __name__ == "__main__":
    unittest.main()
