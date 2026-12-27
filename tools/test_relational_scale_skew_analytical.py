"""Controls for the analytical scale and skew adapter."""

from contextlib import nullcontext
from unittest import TestCase
from unittest.mock import Mock, patch

from . import relational_scale_skew_analytical as driver
from .relational_scale_skew import Fanout, GroupReport


class AnalyticalCorrectnessTests(TestCase):
    def test_shares_matching_group_inputs_and_keeps_fanout_separate(self):
        cases = (GroupReport(1, 4), GroupReport(10, 4), Fanout(1))
        cassie = Mock()
        duckdb = Mock()
        connect = Mock(return_value=nullcontext(duckdb))
        with (
            patch.object(driver, "CASES", cases),
            patch.object(driver, "load_cassie", return_value={"status": "pass"}) as cassie_load,
            patch.object(driver, "load_duckdb", return_value={"status": "pass"}) as duckdb_load,
            patch.object(driver, "answer_cassie", return_value={"status": "pass", "plan": ["a"]}),
            patch.object(driver, "answer_duckdb", return_value={"status": "pass", "plan": ["b"]}),
        ):
            report = driver.check(cassie, connect, RuntimeError, (3,))

        self.assertTrue(report["pass"])
        self.assertEqual(cassie_load.call_count, 2)
        self.assertEqual(duckdb_load.call_count, 2)
        self.assertEqual(connect.call_count, 2)
        self.assertEqual(len(report["scales"][0]["cases"]), 3)

    def test_checks_analytical_answers_before_executing_the_plan(self):
        fixture = Fanout(1).fixture(3)
        connection = Mock()
        connection.execute.return_value = connection
        connection.fetchall.side_effect = [list(fixture.expected), RuntimeError("plan refused")]

        outcome = driver.answer_duckdb(connection, fixture, RuntimeError)

        self.assertEqual(outcome["status"], "pass")
        self.assertEqual(outcome["rows"], list(fixture.expected))
        self.assertIn("plan refused", outcome["plan_error"]["message"])
        self.assertEqual(connection.execute.call_args_list[0].args,
                         (fixture.query("duckdb"), fixture.parameters))

    def test_keeps_loaded_row_count_when_a_later_table_fails(self):
        fixture = Fanout(1).fixture(3)
        connection = Mock()
        connection.execute.side_effect = [None, None, None, RuntimeError("second insert refused")]

        outcome = driver.load_duckdb(connection, fixture, RuntimeError)

        self.assertEqual(outcome["status"], "setup_error")
        self.assertEqual(outcome["phase"], "insert")
        self.assertEqual(outcome["rows_loaded"], 3)
