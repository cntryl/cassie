from decimal import Decimal
import unittest
from unittest.mock import Mock, patch

from tools.parity import rbac_phases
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


class RbacPhaseTests(unittest.TestCase):
    @staticmethod
    def counters(messages, binds):
        return {"pgwire": {
            "messages_total": messages,
            "blocking_started_total": {"pgwire_bind_plan": binds},
            "blocking_completed_total": {"pgwire_bind_plan": binds},
            "blocking_error_total": {},
            "blocking_join_failed_total": {},
            "blocking_elapsed_ms_total": {"pgwire_bind_plan": 0},
        }}

    def test_should_bracket_checked_warmed_pairs_and_preserve_zero_whole_ms_counters(self):
        # Arrange
        log = []
        order = ("postgres", "cassie")
        cursors = {engine: FakeCursor(log, engine, "prepared") for engine in order}
        query = Query("q", "SELECT 1", ((1,),))
        before = self.counters({"parse": 1, "bind": 1, "describe": 1, "execute": 1, "sync": 2}, 1)
        after = self.counters({"parse": 1, "bind": 3, "describe": 3, "execute": 3, "sync": 4}, 3)
        snapshots = iter((before, after))

        def metrics():
            log.append("metrics")
            return next(snapshots)

        # Act
        with patch("tools.parity.perf.WARMUPS", 1):
            result = rbac_phases.measure_batch(cursors, query, "prepared", order, metrics, 2)

        # Assert
        self.assertEqual(result["status"], "complete")
        self.assertEqual([index for index, call in enumerate(log) if call == "metrics"], [2, 7])
        self.assertEqual([item["engine_order"] for item in result["pairs"]], [order, order[::-1]])
        self.assertTrue(all(item[2] == {"prepare": True} for item in log if item != "metrics"))
        delta = result["cassie_pgwire"]["delta"]
        self.assertEqual(delta["frontend_messages"],
                         {"bind": 2, "describe": 2, "execute": 2, "sync": 2})
        self.assertEqual(delta["operations"]["pgwire_bind_plan"],
                         {"started": 2, "completed": 2, "errors": 0, "join_failed": 0, "elapsed_ms": 0})

    def test_should_distinguish_a_prepared_reparse_from_an_exact_answer_mismatch(self):
        # Arrange
        order = ("postgres", "cassie")
        query = Query("q", "SELECT 1", ((1,),))
        before = self.counters({}, 0)
        reparse = self.counters({"parse": 1, "bind": 1, "describe": 1, "execute": 1, "sync": 1}, 1)
        cursors = {engine: FakeCursor([], engine, "prepared") for engine in order}

        # Act
        with patch("tools.parity.perf.WARMUPS", 0):
            unexpected_parse = rbac_phases.measure_batch(
                cursors, query, "prepared", order, Mock(side_effect=[before, reparse]), 1,
            )
            with patch.object(cursors["cassie"], "fetchall", return_value=[(2,)]):
                wrong_answer = rbac_phases.measure_batch(
                    cursors, query, "prepared", order, Mock(return_value=before), 1,
                )

        # Assert
        self.assertEqual(unexpected_parse["status"], "diagnostic_error")
        self.assertEqual(unexpected_parse["cassie_pgwire"]["delta"]["frontend_messages"]["parse"], 1)
        self.assertEqual(wrong_answer["status"], "answer_mismatch")
        self.assertEqual(wrong_answer["engine"], "cassie")
        self.assertIn("expected 1, got 2", wrong_answer["error"]["message"])
        self.assertEqual(set(wrong_answer["pairs"][0]["ms"]), {"postgres"})

    def test_should_reject_missing_counter_maps_and_decreasing_counters(self):
        # Arrange
        before = rbac_phases.snapshot(lambda: self.counters({"query": 5}, 2))
        after = rbac_phases.snapshot(lambda: self.counters({"query": 6}, 1))

        # Act / Assert
        with self.assertRaisesRegex(RuntimeError, "missing pgwire counter map"):
            rbac_phases.snapshot(lambda: {"pgwire": {"messages_total": {}}})
        with self.assertRaisesRegex(RuntimeError, "pgwire counter regressed"):
            rbac_phases.counter_delta(before, after)


if __name__ == "__main__":
    unittest.main()
