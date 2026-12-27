"""Counter accounting tests for the local Linux pgwire diagnostic."""

from io import BytesIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from tools.pgwire_dispatch_diagnose import runtime_metrics, switch_delta, thread_switches


class ThreadSwitchTests(unittest.TestCase):
    def test_sums_deltas_over_the_same_thread_identities(self):
        before = {(10, 100): (3, 2), (11, 104): (9, 1)}
        after = {(10, 100): (5, 2), (11, 104): (12, 3)}
        self.assertEqual(switch_delta(before, after), (5, 2))

    def test_rejects_a_replaced_worker_with_a_reused_thread_id(self):
        with self.assertRaisesRegex(ValueError, "thread identities"):
            switch_delta({(10, 100): (3, 2)}, {(10, 102): (4, 5)})

    def test_rejects_counter_rollback_even_when_another_worker_increases(self):
        before = {(10, 100): (3, 2), (11, 104): (9, 1)}
        after = {(10, 100): (2, 2), (11, 104): (50, 2)}
        with self.assertRaisesRegex(ValueError, "went backwards"):
            switch_delta(before, after)

    def test_reads_both_linux_status_counters_and_thread_starttime(self):
        with TemporaryDirectory() as directory:
            thread = Path(directory) / "101"
            thread.mkdir()
            fields = ["S", *["0"] * 18, "338"]
            (thread / "stat").write_text(f"101 (name with ) parens) {' '.join(fields)}\n")
            (thread / "status").write_text(
                "Name:\tworker\nvoluntary_ctxt_switches:\t25\n"
                "nonvoluntary_ctxt_switches:\t4\n"
            )
            self.assertEqual(thread_switches(Path(directory)), {(101, 338): (25, 4)})


class MetricsAuthenticationTests(unittest.TestCase):
    def test_sends_session_cookie_to_the_metrics_route(self):
        with patch("tools.pgwire_dispatch_diagnose.METRICS_OPENER") as opener:
            opener.open.return_value = BytesIO(
                b'{"pgwire":{"messages_total":{},"worker_observations":{},"query_worker_admission":{}}}'
            )
            metrics = runtime_metrics("http://127.0.0.1:8080/metrics", "fixture-token")
        request = opener.open.call_args.args[0]
        self.assertEqual(request.get_header("Cookie"), "cassie_session=fixture-token")
        self.assertIsNone(request.get_header("Authorization"))
        self.assertEqual(metrics, {"messages": {}, "workers": {}, "admission": {}})

    def test_rejects_invalid_cookie_octets_before_opening_a_connection(self):
        with patch("tools.pgwire_dispatch_diagnose.METRICS_OPENER") as opener:
            for token in ("", "foo; other=bar", "foo\r\nX-Bad: bar", "foo=bar", "föö"):
                with self.subTest(token=token), self.assertRaisesRegex(ValueError, "session token"):
                    runtime_metrics("http://127.0.0.1:8080/metrics", token)
        opener.open.assert_not_called()

    def test_rejects_plain_http_to_a_nonlocal_metrics_endpoint(self):
        with self.assertRaisesRegex(ValueError, "loopback"):
            runtime_metrics("http://example.test/metrics", "fixture-token")


class FailedArmTests(unittest.TestCase):
    def test_preserves_previous_results_and_records_sanitized_failure(self):
        from io import StringIO
        import json

        from tools.pgwire_dispatch_diagnose import record_arm

        output = StringIO()
        self.assertTrue(record_arm(output, {"pair": 1, "arm": 1, "protocol": "simple"},
                                   lambda boundary: {"requests": 3}))

        def invalid(boundary):
            boundary["phase"] = "execution"
            boundary["measurement_start_ns"] = 321
            raise ValueError("dsn=password-private token=private-bearer")

        self.assertFalse(record_arm(output, {"pair": 1, "arm": 2, "protocol": "extended"}, invalid))
        contents = output.getvalue()
        self.assertNotIn("private", contents)
        first, failure = map(json.loads, contents.splitlines())
        self.assertEqual(first["requests"], 3)
        self.assertEqual(failure["status"], "failed")
        self.assertEqual((failure["pair"], failure["arm"], failure["protocol"]), (1, 2, "extended"))
        self.assertEqual(failure["phase"], "execution")
        self.assertEqual(failure["measurement_start_ns"], 321)
        self.assertEqual(failure["error"], "invalid_result_or_observation")
