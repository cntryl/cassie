"""Local controls for the #1751 indexed correctness driver."""

from unittest import TestCase
from unittest.mock import Mock, patch

from psycopg import ProgrammingError

from . import relational_scale_skew_indexed as driver
from .relational_scale_skew import IndexedPage


class IndexedCorrectnessTests(TestCase):
    def setUp(self):
        self.cases = (IndexedPage(50, 20), IndexedPage(50, 100))
        self.expected = [list(case.fixture(3).expected) for case in self.cases]
        self.postgres = Mock()
        self.cassie = Mock()
        self.cursors = {"postgres": self.postgres, "cassie": self.cassie}

    def run_check(self):
        with patch.object(driver, "CASES", self.cases):
            return driver.check(self.cursors, (3,))

    def test_loads_once_per_arm_then_checks_full_pages(self):
        for cursor in self.cursors.values():
            cursor.fetchall.side_effect = [
                self.expected[0], [("actual plan one",)],
                self.expected[1], [("actual plan two",)],
            ]

        report = self.run_check()

        self.assertTrue(report["pass"])
        scale = report["scales"][0]
        self.assertEqual([load["rows_loaded"] for load in scale["setup"].values()], [3, 3])
        self.assertEqual(len(scale["cases"]), 2)
        second = scale["cases"][1]
        self.assertEqual(second["arms"]["postgres"]["rows"], self.expected[1])
        self.assertEqual(second["arms"]["cassie"]["plan"], ["actual plan two"])
        bindings = [
            call.args[1] for call in self.cassie.execute.call_args_list
            if len(call.args) == 2 and isinstance(call.args[0], str)
        ]
        self.assertEqual(bindings, [(500, 20), (500, 20), (500, 100), (500, 100)])

    def test_preserves_setup_failure_and_checks_the_other_arm(self):
        self.cassie.execute.side_effect = ProgrammingError("load refused")
        self.postgres.fetchall.side_effect = [
            self.expected[0], [("plan",)], self.expected[1], [("plan",)],
        ]

        report = self.run_check()

        self.assertFalse(report["pass"])
        scale = report["scales"][0]
        self.assertEqual(scale["setup"]["cassie"]["phase"], "schema")
        self.assertEqual(scale["cases"][0]["arms"]["cassie"]["status"], "not_run")
        self.assertEqual(scale["cases"][1]["arms"]["postgres"]["status"], "pass")

    def test_distinguishes_query_error_row_mismatch_and_missing_plan(self):
        self.postgres.fetchall.side_effect = [
            self.expected[0], ProgrammingError("plan refused"),
            self.expected[1], [("plan",)],
        ]
        self.cassie.fetchall.side_effect = [
            ProgrammingError("query refused"), [], [("plan",)],
        ]

        report = self.run_check()

        self.assertFalse(report["pass"])
        first, second = report["scales"][0]["cases"]
        self.assertEqual(first["arms"]["postgres"]["status"], "pass")
        self.assertIn("plan refused", first["arms"]["postgres"]["plan_error"]["message"])
        self.assertEqual(first["arms"]["cassie"]["status"], "query_error")
        self.assertEqual(second["arms"]["cassie"]["status"], "mismatch")
        self.assertIn("expected 3 rows", second["arms"]["cassie"]["difference"])


class IndexedTimingArchitectureTests(TestCase):
    def test_rejects_mixed_image_architectures_before_starting_servers(self):
        import json
        from pathlib import Path
        from tempfile import TemporaryDirectory

        inspection = [{"Id": "sha256:cassie", "Architecture": "arm64", "Config": {"Labels": {}}}]
        with TemporaryDirectory() as directory:
            output = Path(directory) / "receipt.json"
            argv = ["indexed", "--cassie-image", "candidate", "--samples", "1",
                    "--output", str(output)]
            with (
                patch("sys.argv", argv),
                patch.object(driver, "git", return_value="revision"),
                patch.object(driver, "docker", return_value=json.dumps(inspection)),
                patch.object(driver, "architecture", return_value="amd64") as architecture,
                patch.object(driver, "servers") as servers,
            ):
                self.assertEqual(driver.main(), 1)
            receipt = json.loads(output.read_text())

        architecture.assert_called_once_with(driver.POSTGRES)
        servers.assert_not_called()
        self.assertEqual(receipt["timing_profile"]["engine_architectures"],
                         {"cassie": "arm64", "postgres": "amd64"})
        self.assertFalse(receipt["timing_profile"]["matched_engine_boundaries"])
        self.assertIn("architecture", receipt["setup_error"]["message"])


class IndexedRuntimeEvidenceTests(TestCase):
    @staticmethod
    def metrics(scans, rows, *,
                index="postgres.scale_indexed_10000.scale_pages_score_id", mode="range_scan"):
        return {
            "read_paths": {
                "range_scans": scans,
                "collection_scans": 5,
                "index_candidate_reads": 0,
                "last_index_scan_collection": "postgres.scale_indexed_10000.scale_pages",
                "last_index_scan_index": index,
                "last_index_scan_mode": mode,
                "last_index_scan_rows": rows,
            },
            "storage": {"data": {"reads": 20}},
            "parallel_scans": {"workers": 0},
        }

    def test_replays_exact_same_page_and_keeps_scope_and_unavailable_counters(self):
        fixture = IndexedPage(1, 20).fixture(10000)
        cursor = Mock()
        cursor.fetchall.return_value = list(fixture.expected)
        before = self.metrics(8, 800)
        after = self.metrics(9, 20)
        after["storage"]["data"]["reads"] = 23
        metrics = Mock(side_effect=[before, after])

        result = driver.replay_runtime_evidence(cursor, fixture, 10000, metrics)

        self.assertEqual(result["status"], "pass")
        self.assertEqual(result["scope"], "runtime_window")
        self.assertEqual(result["route"]["last_index_scan_rows"], 20)
        self.assertEqual(result["runtime_deltas"]["range_scans"], 1)
        self.assertEqual(result["runtime_deltas"]["data_reads"], 3)
        self.assertIsNone(result["runtime_deltas"]["index_candidate_rows"])
        self.assertEqual(result["runtime_deltas"]["parallel_scan_workers"], 0)
        self.assertEqual(result["rows"], list(fixture.expected))
        cursor.execute.assert_called_once_with(fixture.query("cassie"), fixture.parameters)
        self.assertEqual(metrics.call_count, 2)

    def test_rejects_stale_multiple_wrong_index_and_zero_row_observations(self):
        fixture = IndexedPage(1, 20).fixture(10000)
        cursor = Mock()
        cursor.fetchall.return_value = list(fixture.expected)
        for after in [
            self.metrics(8, 20),
            self.metrics(10, 20),
            self.metrics(9, 20, index="postgres.scale_indexed_10000.unrelated_scale_pages_score_id"),
            self.metrics(9, 20, index="postgres.scale_indexed_100000.scale_pages_score_id"),
            self.metrics(9, 20, index="scale_pages_score_id"),
            self.metrics(9, 0),
            self.metrics(9, 21),
            self.metrics(9, 20, mode="prefix_scan"),
        ]:
            with self.subTest(after=after):
                result = driver.replay_runtime_evidence(
                    cursor, fixture, 10000, Mock(side_effect=[self.metrics(8, 20), after]),
                )
                self.assertEqual(result["status"], "unverified_route")

    def test_replays_after_existing_check_without_rewriting_timed_samples(self):
        cursor = Mock()
        report = {"pass": True, "scales": [{"rows": 10000, "setup": {"cassie": {"status": "pass"}},
                                             "cases": [{
            "selectivity": 1, "limit": 20, "arms": {"cassie": {
                "status": "pass", "timing": {"status": "pass", "latencies_ns": [42]},
            }},
        }]}]}
        replay = {"status": "unverified_route"}
        with patch.object(driver, "replay_runtime_evidence", return_value=replay) as replay_page:
            driver.add_runtime_evidence(report, cursor, Mock())

        self.assertFalse(report["pass"])
        arm = report["scales"][0]["cases"][0]["arms"]["cassie"]
        self.assertEqual(arm["timing"]["latencies_ns"], [42])
        self.assertEqual(arm["runtime_evidence"], replay)
        fixture = replay_page.call_args.args[1]
        expected = IndexedPage(1, 20).fixture(10000)
        self.assertEqual((fixture.sql, fixture.parameters, fixture.expected),
                         (expected.sql, expected.parameters, expected.expected))

    def test_metrics_login_is_only_to_disposable_loopback_and_uses_session_cookie(self):
        from io import BytesIO
        from email.message import Message

        login = BytesIO()
        login.headers = Message()
        login.headers["Set-Cookie"] = "cassie_session=fixture-token; HttpOnly; Path=/"
        with patch.object(driver, "METRICS_OPENER") as opener:
            opener.open.side_effect = [login, BytesIO(b'{"read_paths": {}}')]
            fetch = driver.indexed_metrics(driver.Server("cassie", 15432, "private", 18080))
            self.assertEqual(fetch(), {"read_paths": {}})

        request, metrics = [call.args[0] for call in opener.open.call_args_list]
        self.assertEqual(request.full_url, "http://127.0.0.1:18080/api/v1/auth/login")
        self.assertEqual(metrics.full_url, "http://127.0.0.1:18080/metrics")
        self.assertEqual(metrics.get_header("Cookie"), "cassie_session=fixture-token")
        self.assertIsNone(metrics.get_header("Authorization"))

    def test_disposable_rest_publication_is_opt_in_and_rejects_nonloopback_binding(self):
        from contextlib import ExitStack, nullcontext
        import json

        from .parity import docker as parity_docker

        for expose, host, accepted in ((False, "0.0.0.0", True),
                                       (True, "127.0.0.1", True),
                                       (True, "0.0.0.0", False)):
            with self.subTest(expose=expose, host=host):
                ports = {"5432/tcp": [{"HostPort": "15432"}],
                         "8080/tcp": [{"HostIp": host, "HostPort": "18080"}]}
                inspect = json.dumps([{"NetworkSettings": {"Ports": ports}}])
                with (
                    patch.object(parity_docker, "docker",
                                 side_effect=["exact-container", "", inspect, ""]) as docker,
                    patch.object(parity_docker.Server, "connect",
                                 return_value=nullcontext(Mock())),
                    patch.object(parity_docker, "verify"),
                    ExitStack() as stack,
                ):
                    if accepted:
                        server = parity_docker.start(stack, "cassie", "image", driver.PROFILE,
                                                     expose_rest=expose)
                        self.assertEqual(server.rest_port, 18080 if expose else None)
                    else:
                        with self.assertRaisesRegex(RuntimeError, "only on host loopback"):
                            parity_docker.start(stack, "cassie", "image", driver.PROFILE,
                                                expose_rest=expose)
                options = docker.call_args_list[0].args
                self.assertEqual("127.0.0.1::8080" in options, expose)
                expected = "0.0.0.0:8080" if expose else "127.0.0.1:0"
                self.assertIn(f"CASSIE_REST_LISTEN={expected}", options)
                self.assertEqual(docker.call_args.args, (
                    "container", "rm", "--force", "--volumes", "exact-container",
                ))

    def test_keeps_fetched_rows_when_the_after_metrics_snapshot_is_malformed(self):
        fixture = IndexedPage(1, 20).fixture(10000)
        rows = list(fixture.expected)
        for malformed in ([], {"read_paths": None}, {"storage": {"data": None}}):
            with self.subTest(malformed=malformed):
                cursor = Mock()
                cursor.fetchall.return_value = rows
                evidence = driver.replay_runtime_evidence(
                    cursor, fixture, 10000,
                    Mock(side_effect=[self.metrics(8, 20), malformed]),
                )

                self.assertEqual(evidence["status"], "diagnostic_error")
                self.assertIn("metrics", evidence["error"]["message"])
                self.assertEqual(evidence["rows"], rows)
                self.assertIsNone(evidence["difference"])

    def test_requires_comparable_data_reads_and_stable_optional_heap_counts(self):
        fixture = IndexedPage(1, 20).fixture(10000)
        cursor = Mock()
        cursor.fetchall.return_value = list(fixture.expected)
        before = self.metrics(8, 20)
        unchanged = self.metrics(9, 20)
        missing = self.metrics(9, 20)
        missing["storage"]["data"].pop("reads")
        rollback = self.metrics(9, 20)
        rollback["storage"]["data"]["reads"] = 19
        heap_rows = self.metrics(9, 20)
        heap_rows["read_paths"]["collection_scan_rows"] = 1
        candidate_rows = self.metrics(9, 20)
        candidate_rows["read_paths"]["index_candidate_rows"] = 1

        for after, status in [
            (unchanged, "pass"), (missing, "unverified_route"), (rollback, "unverified_route"),
            (heap_rows, "unverified_route"), (candidate_rows, "unverified_route"),
        ]:
            with self.subTest(after=after):
                evidence = driver.replay_runtime_evidence(
                    cursor, fixture, 10000, Mock(side_effect=[before, after]),
                )
                self.assertEqual(evidence["status"], status)
                if status == "pass":
                    self.assertEqual(evidence["runtime_deltas"]["data_reads"], 0)
