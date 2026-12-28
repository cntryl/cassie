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


class AnalyticalMeasurementTests(TestCase):
    def test_preserves_reported_zero_and_separates_runtime_window_values(self):
        plan = [
            "scan_rows=1000 fallback_reason=planned "
            "actual_rows=1 statement_peak_accounted_memory_bytes=4096 "
            "runtime_diagnostics_scope=runtime_window "
            "column_vector_workers_delta=0 "
            "diagnostics=storage_reads_delta:3,candidate_count_delta:0,"
            "parallel_aggregation_workers_delta:2,result_count_delta:1"
        ]
        work = driver.cassie_work(plan, 1)

        self.assertEqual(work["status"], "pass")
        self.assertEqual(work["statement"]["candidate_count_delta"], 0)
        self.assertEqual(work["statement"]["statement_peak_accounted_memory_bytes"], 4096)
        self.assertEqual(work["runtime_window"]["column_vector_workers_delta"], 0)
        self.assertEqual(work["runtime_window"]["parallel_aggregation_workers_delta"], 2)
        self.assertIsNone(work["statement"]["observed_source_rows"])
        self.assertIsNone(work["statement"]["actual_fallback_reason"])
        self.assertNotIn("scan_rows", work["statement"])

    def test_rejects_missing_peak_and_wrong_explain_row_count(self):
        self.assertEqual(driver.cassie_work(["actual_rows=1"], 1)["status"], "incomplete")
        plan = ["actual_rows=2 statement_peak_accounted_memory_bytes=0"]
        self.assertEqual(driver.cassie_work(plan, 1)["status"], "incomplete")

    def test_runs_the_profile_after_checked_timing_with_the_same_parameters(self):
        from .relational_scale_skew_timing import Timing

        fixture = Fanout(1).fixture(3)
        connection = Mock()
        connection.execute.return_value = connection
        connection.fetchall.side_effect = [list(fixture.expected), [("analyze", "plan")]]
        calls = []
        with (
            patch.object(driver, "sample_queries",
                         side_effect=lambda *_: calls.append("timing") or {"status": "pass"}),
            patch.object(driver, "profile_duckdb",
                         side_effect=lambda *_: calls.append("profile") or {"status": "pass"}),
        ):
            arm = driver.answer_duckdb(connection, fixture, RuntimeError, Timing(2, 1),
                                       profile=True)

        self.assertEqual(calls, ["timing", "profile"])
        self.assertEqual(arm["timing"]["status"], "pass")
        self.assertEqual(arm["profile"]["status"], "pass")
        self.assertEqual(connection.execute.call_args_list[1].args,
                         ("EXPLAIN ANALYZE " + fixture.query("duckdb"), fixture.parameters))

    def test_sidecar_uses_registered_cases_and_keeps_profile_engine_specific(self):
        from io import StringIO
        import json

        cases = {"fanout-1": [Fanout(1)]}
        connect = Mock(return_value=nullcontext(Mock()))
        requests = StringIO(
            '{"action":"load","scale":10000,"group":"fanout-1"}\n'
            '{"action":"answer","case":0,"timing":{"samples":2,"warmups":1}}\n'
        )
        responses = StringIO()
        with (
            patch.object(driver, "case_groups", return_value=cases),
            patch.object(driver, "load_duckdb", return_value={"status": "pass"}),
            patch.object(driver, "answer_duckdb", return_value={"status": "pass"}) as answer,
        ):
            driver.serve_duckdb(requests, responses, connect, RuntimeError)

        self.assertEqual([json.loads(line)["status"] for line in responses.getvalue().splitlines()],
                         ["pass", "pass"])
        self.assertEqual(answer.call_args.args[1].query("duckdb"), Fanout(1).fixture(10000).sql)
        self.assertTrue(answer.call_args.kwargs["profile"])

    def test_only_accepts_pinned_worker_image_matching_cassie_architecture(self):
        from . import relational_scale_skew_duckdb as container

        digest = "sha256:" + "a" * 64
        cassie = {"Os": "linux", "Architecture": "arm64"}
        with patch.object(container, "docker", return_value=
                          '[{"Os": "linux", "Architecture": "amd64"}]') as docker:
            with self.assertRaisesRegex(ValueError, "pinned"):
                container.worker_image("duckdb:latest", cassie)
            docker.assert_not_called()
            with self.assertRaisesRegex(ValueError, "same OS and architecture"):
                container.worker_image(digest, cassie)

    def test_keeps_incomplete_duckdb_profile_without_inventing_worker_counts(self):
        fixture = Fanout(1).fixture(3)
        connection = Mock()
        connection.execute.return_value = connection
        connection.fetchall.return_value = list(fixture.expected)
        with patch.object(driver.Path, "read_text", return_value='{"system_peak_buffer_memory":0}'):
            profile = driver.profile_duckdb(connection, fixture, RuntimeError)

        self.assertEqual(profile["status"], "incomplete")
        self.assertEqual(profile["raw"], {"system_peak_buffer_memory": 0})
        self.assertIsNone(profile["actual_workers"])
        connection.execute.assert_any_call(fixture.query("duckdb"), fixture.parameters)
        self.assertEqual(connection.execute.call_args.args, ("PRAGMA disable_profiling",))

    def test_keeps_checked_timing_when_authoritative_work_is_missing(self):
        worker = Mock()
        worker.request.side_effect = [
            {"status": "pass"},
            {"status": "pass", "plan": ["duckdb"], "profile": {"status": "pass"},
             "timing": {"status": "pass"}},
        ]
        with (
            patch.object(driver, "case_groups", return_value={"fanout-1": [Fanout(1)]}),
            patch.object(driver, "load_cassie", return_value={"status": "pass"}),
            patch.object(driver, "answer_cassie", return_value={
                "status": "pass", "plan": ["actual_rows=1"],
                "timing": {"status": "pass", "latencies_ns": [40]},
            }),
        ):
            report = driver.check(Mock(), None, RuntimeError, (10000,), worker=worker)

        self.assertFalse(report["pass"])
        cassie = report["scales"][0]["cases"][0]["arms"]["cassie"]
        self.assertEqual(cassie["work"]["status"], "incomplete")
        self.assertEqual(cassie["timing"]["latencies_ns"], [40])

    def test_stops_timing_after_worker_transport_failure_and_retains_completed_cases(self):
        from .relational_scale_skew_duckdb import DuckdbTransportError
        from .relational_scale_skew_timing import Timing

        worker = Mock()
        worker.request.side_effect = [
            {"status": "pass"},
            {"status": "pass", "plan": ["duckdb"], "profile": {"status": "pass"},
             "timing": {"status": "pass", "latencies_ns": [30]}},
            DuckdbTransportError("container transport failed"),
        ]
        with (
            patch.object(driver, "case_groups", return_value={
                "report-4": [GroupReport(1, 4), GroupReport(10, 4), GroupReport(50, 4)],
                "fanout-1": [Fanout(1)],
            }),
            patch.object(driver, "load_cassie", return_value={"status": "pass"}) as load,
            patch.object(driver, "answer_cassie", return_value={
                "status": "pass", "plan": ["actual_rows=1"],
                "timing": {"status": "pass", "latencies_ns": [40]},
            }) as answer,
        ):
            report = driver.check(Mock(), None, RuntimeError, (10000, 100000),
                                  Timing(1, 0), worker=worker)

        self.assertFalse(report["pass"])
        self.assertIn("container transport failed", report["worker_error"]["message"])
        self.assertEqual(len(report["scales"]), 1)
        preserved, interrupted = report["scales"][0]["cases"]
        self.assertEqual(preserved["arms"]["duckdb"]["timing"]["latencies_ns"], [30])
        self.assertEqual(interrupted["arms"]["duckdb"]["status"], "worker_error")
        self.assertEqual(worker.request.call_count, 3)
        self.assertEqual(answer.call_count, 2)
        self.assertEqual(load.call_count, 1)

    def test_reports_invalid_profile_values_without_losing_the_raw_profile(self):
        import json

        fixture = Fanout(1).fixture(3)
        connection = Mock()
        connection.execute.return_value = connection
        connection.fetchall.return_value = list(fixture.expected)
        raw = {"system_peak_buffer_memory": None, "cumulative_rows_scanned": -1,
               "children": {}}
        with patch.object(driver.Path, "read_text", return_value=json.dumps(raw)):
            profile = driver.profile_duckdb(connection, fixture, RuntimeError)

        self.assertEqual(profile["status"], "incomplete")
        self.assertEqual(profile["raw"], raw)
        self.assertEqual(set(profile["invalid_fields"]), set(raw))
        self.assertEqual(profile["rows_returned"], len(fixture.expected))

    def test_missing_native_duckdb_fails_before_building_cassie(self):
        import json
        import sys
        from tempfile import TemporaryDirectory

        with TemporaryDirectory() as directory:
            output = driver.Path(directory) / "receipt.json"
            with (
                patch.dict(sys.modules, {"duckdb": None}),
                patch.object(sys, "argv", ["analytical", "--output", str(output)]),
                patch.object(driver, "build_cassie") as build,
                patch.object(driver, "docker") as docker,
            ):
                self.assertEqual(driver.main(), 1)
            build.assert_not_called()
            docker.assert_not_called()
            self.assertIn("duckdb", json.loads(output.read_text())["setup_error"]["message"])
