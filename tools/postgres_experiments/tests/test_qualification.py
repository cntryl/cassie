import unittest

from tools.postgres_experiments.qualification import measure_pair, statement_metrics
from tools.postgres_experiments.measure import Target
from tools.postgres_experiments.model import Query
from tools.postgres_experiments.tests.test_measure import Cursor


class QualificationTests(unittest.TestCase):
    def test_should_reject_stale_join_strategy_on_a_fact_only_scan(self):
        # Arrange
        before = {"joins": {"executions": 9, "last_strategy": "indexed_join_chain"}}
        after = {**before, "column_batches": {"rows_total": 12000}}

        # Act
        result = statement_metrics(before, after)

        # Assert
        self.assertIsNone(result["join_strategy"])
        self.assertEqual(result["joins"], {})

    def test_should_report_new_executions_even_when_join_strategy_is_unchanged(self):
        # Arrange
        before = {"joins": {"executions": 9, "last_strategy": "indexed_join_chain"}}
        after = {"joins": {"executions": 10, "last_strategy": "indexed_join_chain"}}

        # Act
        result = statement_metrics(before, after)

        # Assert
        self.assertEqual(result["join_strategy"], "indexed_join_chain")
        self.assertEqual(result["joins"], {"executions": 1})

    def test_should_count_exactly_five_untimed_requests_per_engine(self):
        # Arrange
        calls = []
        query = Query("sum", "SELECT 3", ((3,),))
        targets = tuple(Target(name, Cursor(name, calls, [[(3,)]] * 105), query.sql)
                        for name in ("before", "after"))

        # Act
        result = measure_pair(query, targets, reverse=True)

        # Assert
        self.assertEqual(len(calls), 210)
        self.assertEqual(result["status"], "passed")
        self.assertEqual([engine for engine, _ in calls[10:14]], ["after", "before", "before", "after"])
        self.assertEqual(len(result["engines"]["after"]["samples_ms"]), 100)
        self.assertEqual(result["first_measured"], "after")
