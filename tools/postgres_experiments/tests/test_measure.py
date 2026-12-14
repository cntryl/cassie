from decimal import Decimal
import unittest

from tools.postgres_experiments.measure import Target, compare
from tools.postgres_experiments.model import Query


class Cursor:
    def __init__(self, name, calls, results):
        self.name = name
        self.calls = calls
        self.results = iter(results)

    def execute(self, statement):
        self.calls.append((self.name, statement))

    def fetchall(self):
        return next(self.results)


class CompareTests(unittest.TestCase):
    def test_should_exclude_wrong_results_before_warming_or_measuring(self):
        # Arrange
        calls = []
        query = Query("balance", "SELECT balance", ((12,),))
        correct = Target("postgres", Cursor("postgres", calls, [[(12,)]]), query.sql)
        wrong = Target("cassie", Cursor("cassie", calls, [[(13,)]]), query.sql)

        # Act
        result = compare(query, (correct, wrong), warmups=1, samples=2, explain=False)

        # Assert
        self.assertEqual(result["status"], "failed")
        self.assertEqual(result["engines"]["postgres"], {"status": "verified"})
        self.assertEqual(result["engines"]["cassie"]["status"], "mismatch")
        self.assertEqual(len(calls), 2)
        self.assertNotIn("comparison", result)

    def test_should_measure_both_engines_in_alternating_order(self):
        # Arrange
        calls = []
        query = Query("balance", "SELECT balance", ((12,),))
        left = Target("postgres", Cursor("postgres", calls, [[(Decimal(12),)]] * 3), query.sql)
        right = Target("cassie", Cursor("cassie", calls, [[(12,)]] * 3), query.sql)

        # Act
        result = compare(query, (left, right), warmups=0, samples=2, explain=False)

        # Assert
        self.assertEqual(result["status"], "passed")
        self.assertEqual([engine for engine, _ in calls], [
            "postgres", "cassie", "postgres", "cassie", "cassie", "postgres",
        ])
        for engine in ("postgres", "cassie"):
            self.assertEqual(len(result["engines"][engine]["samples_ms"]), 2)

    def test_should_discard_all_timings_if_any_sample_changes_the_result(self):
        # Arrange
        calls = []
        query = Query("permission", "SELECT permission", ((1,),))
        left = Target("postgres", Cursor("postgres", calls, [[(1,)]] * 3), query.sql)
        right = Target("cassie", Cursor("cassie", calls, [[(1,)], [(1,)], [(True,)]]), query.sql)

        # Act
        result = compare(query, (left, right), warmups=0, samples=2, explain=False)

        # Assert
        self.assertEqual(result["status"], "failed")
        self.assertEqual(result["engines"]["cassie"]["phase"], "timing")
        for engine in ("postgres", "cassie"):
            self.assertNotIn("samples_ms", result["engines"][engine])

    def test_should_keep_failed_result_and_add_diagnostic_plans(self):
        # Arrange
        calls = []
        query = Query("balance", "SELECT balance", ((12,),))
        left = Target("postgres", Cursor("postgres", calls, [[(12,)]]), query.sql)
        right = Target(
            "cassie", Cursor("cassie", calls, [[(13,)], [("plan",)], [("executed plan",)]]), query.sql
        )

        # Act
        result = compare(query, (left, right), warmups=1, samples=3, explain=True)

        # Assert
        rejected = result["engines"]["cassie"]
        self.assertEqual(result["status"], "failed")
        self.assertEqual(rejected["status"], "mismatch")
        self.assertEqual(rejected["explain"], ["plan"])
        self.assertEqual(rejected["explain_analyze"], ["executed plan"])
        self.assertNotIn("samples_ms", rejected)
