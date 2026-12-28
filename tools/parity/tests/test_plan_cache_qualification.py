"""Deterministic controls for the controlled projection plan-cache probe."""

from itertools import chain, repeat
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import MagicMock, Mock, patch
from io import BytesIO

from psycopg import OperationalError

from tools.parity import plan_cache_qualification as probe


class PlanCacheQualificationTests(TestCase):
    @staticmethod
    def counters(hits=10, entries=6):
        return {
            "plan_cache": {"hits": hits, "misses": 2, "entries": entries},
            "query_cache": {"l1_hits": hits, "l1_misses": 2, "l2_hits": 0,
                            "l2_misses": 2, "candidate_promotions": 1},
            "execution_result_cache": {"hits": 0},
        }

    def test_rejects_incomplete_metrics_and_result_cache_hits(self):
        for invalid in [None, {"plan_cache": None}]:
            with self.assertRaisesRegex(RuntimeError, "missing"):
                probe.snapshot(lambda: invalid)
        missing = self.counters()
        del missing["query_cache"]["candidate_promotions"]
        with self.assertRaisesRegex(RuntimeError, "missing"):
            probe.snapshot(lambda: missing)
        cached = self.counters()
        cached["execution_result_cache"]["hits"] = 1
        with self.assertRaisesRegex(RuntimeError, "result cache"):
            probe.snapshot(lambda: cached)

    def test_preserves_completed_reads_when_the_metrics_endpoint_fails(self):
        reader, writer = Mock(), Mock()
        reader.fetchall.return_value = [(1, "user-000001")]
        writer.fetchall.return_value = []
        metrics = Mock(side_effect=[self.counters(), self.counters(11), RuntimeError("metrics unavailable")])
        report = probe.run_cycles(reader, writer, (probe.queries()[0],), 1, metrics)
        self.assertFalse(report["pass"])
        self.assertEqual(report["cycles"][0]["reads"][0]["cache_delta"]["plan_cache.hits"], 1)
        self.assertEqual(report["cycles"][0]["status"], "metrics_error")
        self.assertEqual(report["cycles"][0]["failed_read_position"], 2)

    def test_uses_authenticated_metrics_for_the_same_disposable_server(self):
        server = probe.Server("cassie", 5432, "test-password", 8080)
        login = MagicMock()
        login.headers.get_all.return_value = ["cassie_session=test-session; HttpOnly"]
        login.__enter__.return_value = login
        metrics = BytesIO(json.dumps(self.counters(11, 2)).encode())
        with patch.object(probe.METRICS_OPENER, "open", side_effect=[login, metrics]) as transport:
            read = probe.metrics_reader(server)
            result = probe.snapshot(read)
        self.assertEqual(result["plan_cache.hits"], 11)
        self.assertEqual(result["query_cache.candidate_promotions"], 1)
        login_request, metrics_request = [call.args[0] for call in transport.call_args_list]
        self.assertEqual(login_request.full_url, "http://127.0.0.1:8080/api/v1/auth/login")
        self.assertEqual(metrics_request.full_url, "http://127.0.0.1:8080/metrics")
        self.assertEqual(metrics_request.get_header("Cookie"), "cassie_session=test-session")
        self.assertNotIn("test-password", metrics_request.full_url)

    def test_separates_cache_gauges_from_counter_deltas_and_rejects_resets(self):
        reader = Mock()
        reader.fetchall.return_value = [(1, "user-000001")]
        query = probe.queries()[0]
        before = self.counters()
        after = self.counters(11, 5)
        result = probe.read_once(reader, query, Mock(side_effect=[before, after]))
        self.assertEqual(result["cache_delta"]["plan_cache.hits"], 1)
        self.assertEqual(result["cache_delta"]["plan_cache.misses"], 0)
        self.assertEqual(result["cache_entries"], {"before": 6, "after": 5})
        with self.assertRaisesRegex(RuntimeError, "counter"):
            probe.read_once(reader, query, Mock(side_effect=[after, before]))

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


    def test_preserves_completed_cycles_when_final_readback_fails(self):
        reader = Mock()
        writer = Mock()
        reader.fetchall.return_value = [(1, "user-000001")]
        writer.fetchall.side_effect = OperationalError("readback disconnected")

        report = probe.run_cycles(reader, writer, (probe.queries()[0],), 1)

        self.assertFalse(report["pass"])
        self.assertEqual(len(report["cycles"]), 3)
        self.assertTrue(all(cycle["status"] == "pass" for cycle in report["cycles"]))
        verification = report["writer_verification"]
        self.assertEqual(verification["expected"], [(2, "active")])
        self.assertEqual(verification["status"], "query_error")
        self.assertIn("readback disconnected", verification["error"]["message"])

    def test_fails_the_command_when_cleanup_fails_after_success(self):
        def start_with_failed_cleanup(stack, *_, expose_rest):
            self.assertTrue(expose_rest)
            stack.callback(Mock(side_effect=RuntimeError("container cleanup failed")))
            return MagicMock()

        with TemporaryDirectory() as directory:
            output = Path(directory) / "receipt.json"
            with (
                patch("sys.argv", ["probe", "--cassie-image", "image", "--output", str(output)]),
                patch.object(probe, "git", return_value="revision"),
                patch.object(probe, "docker", return_value=(
                    '[{"Id": "fixture", "Config": {}, "Architecture": "arm64"}]'
                )),
                patch.object(probe, "start", side_effect=start_with_failed_cleanup),
                patch.object(probe, "load"),
                patch.object(probe, "metrics_reader"),
                patch.object(probe, "run_cycles", return_value={"pass": True, "cycles": [{"id": 1}]}),
            ):
                result = probe.main()
            report = json.loads(output.read_text())

        self.assertEqual(result, 1)
        self.assertFalse(report["pass"])
        self.assertEqual(report["cycles"], [{"id": 1}])
        self.assertIn("container cleanup failed", report["setup_or_transport_error"]["message"])
