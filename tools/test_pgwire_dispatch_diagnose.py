"""Counter accounting tests for the local Linux pgwire diagnostic."""

from io import BytesIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

from tools.pgwire_dispatch_diagnose import measure, runtime_metrics, switch_delta, thread_switches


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
            self.assertEqual(thread_switches(Path(directory)), {(101, 338, "worker"): (25, 4)})

    def test_retains_thread_class_contributions_without_losing_totals(self):
        from tools.pgwire_dispatch_diagnose import switches_by_thread_name

        before = {(10, 100, "worker"): (3, 2), (11, 104, "worker"): (9, 1), (12, 106, "main"): (4, 1)}
        after = {(10, 100, "worker"): (5, 2), (11, 104, "worker"): (12, 3), (12, 106, "main"): (4, 2)}
        self.assertEqual(switches_by_thread_name(before, after), {
            "worker": {"threads": 2, "voluntary": 5, "involuntary": 2},
            "main": {"threads": 1, "voluntary": 0, "involuntary": 1},
        })
        self.assertEqual(switch_delta(before, after), (5, 3))

    def test_rejects_a_thread_name_change_during_an_arm(self):
        from tools.pgwire_dispatch_diagnose import switches_by_thread_name

        with self.assertRaisesRegex(ValueError, "thread identities"):
            switches_by_thread_name({(10, 100, "start"): (3, 2)}, {(10, 100, "end"): (3, 2)})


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
        self.assertEqual(metrics, {"messages": {}, "workers": {}, "admission": {},
                                   "worker_elapsed_ns": {}})

    def test_rejects_invalid_cookie_octets_before_opening_a_connection(self):
        with patch("tools.pgwire_dispatch_diagnose.METRICS_OPENER") as opener:
            for token in ("", "foo; other=bar", "foo\r\nX-Bad: bar", "foo=bar", "föö"):
                with self.subTest(token=token), self.assertRaisesRegex(ValueError, "session token"):
                    runtime_metrics("http://127.0.0.1:8080/metrics", token)
        opener.open.assert_not_called()

    def test_rejects_plain_http_to_a_nonlocal_metrics_endpoint(self):
        with self.assertRaisesRegex(ValueError, "loopback"):
            runtime_metrics("http://example.test/metrics", "fixture-token")


class WorkerElapsedTests(unittest.TestCase):
    def test_retains_elapsed_snapshots_and_deltas_without_changing_worker_counts(self):
        phase = "dispatch_to_start_elapsed_ns"
        before = {
            "pgwire_simple_query": {"workers": 3, phase: 100, "operation_elapsed_ns": 70},
            "unobserved": {"workers": 1, "operation_elapsed_ns": None},
        }
        after = {
            "pgwire_simple_query": {"workers": 4, phase: 135, "operation_elapsed_ns": 70,
                                    "cleanup_elapsed_ns": 22},
            "pgwire_copy_parse": {"workers": 1, phase: 45, "cleanup_elapsed_ns": 0},
            "unobserved": {"workers": 1, "operation_elapsed_ns": None},
        }

        def response(queries, observations):
            return BytesIO(json.dumps({"pgwire": {
                "messages_total": {"query": queries},
                "query_worker_admission": {},
                "worker_observations": observations,
            }}).encode())

        pool = Mock()
        pool.submit.return_value.result.return_value = [30]
        with (
            patch("tools.pgwire_dispatch_diagnose.METRICS_OPENER") as opener,
            patch("tools.pgwire_dispatch_diagnose.thread_switches", return_value={(1, 2, "worker"): (4, 5)}),
            patch("tools.pgwire_dispatch_diagnose.perf_counter_ns", side_effect=[10, 50]),
        ):
            opener.open.side_effect = [response(7, before), response(8, after)]
            result = measure(pool, [Mock()], "simple", 1, Path("/proc/fake/task"),
                             "http://127.0.0.1:8080/metrics", "fixture-token", {})

        self.assertEqual(result["completed_blocking_workers"],
                         {"pgwire_copy_parse": 1, "pgwire_simple_query": 1})
        self.assertEqual(result["client_latencies_ns"], [[30]])
        self.assertEqual(result["switches_by_thread_name"]["worker"]["threads"], 1)
        elapsed = result["blocking_worker_elapsed_ns"]
        self.assertEqual(elapsed["pgwire_simple_query"][phase],
                         {"before": 100, "after": 135, "delta": 35})
        self.assertEqual(elapsed["pgwire_simple_query"]["operation_elapsed_ns"],
                         {"before": 70, "after": 70, "delta": 0})
        self.assertEqual(elapsed["pgwire_simple_query"]["cleanup_elapsed_ns"],
                         {"before": None, "after": 22, "delta": None})
        self.assertEqual(elapsed["pgwire_copy_parse"][phase],
                         {"before": None, "after": 45, "delta": 45})
        self.assertEqual(elapsed["pgwire_copy_parse"]["cleanup_elapsed_ns"],
                         {"before": None, "after": 0, "delta": 0})
        self.assertEqual(elapsed["unobserved"]["operation_elapsed_ns"],
                         {"before": None, "after": None, "delta": None})

    def test_rejects_elapsed_counter_rollback_without_changing_count_validation(self):
        from tools.pgwire_dispatch_diagnose import worker_elapsed_delta

        before = {"worker": {"cleanup_elapsed_ns": 10}}
        after = {"worker": {"cleanup_elapsed_ns": 9}}
        with self.assertRaisesRegex(ValueError, "cleanup_elapsed_ns.*went backwards"):
            worker_elapsed_delta(before, after)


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

    def test_records_fixed_codes_for_internal_observation_failures(self):
        from io import StringIO

        from tools.pgwire_dispatch_diagnose import record_arm

        stable = {(1, 2): (4, 5)}
        cases = [
            ("thread_identity_changed", {(1, 3): (4, 5)}, {"query": 8}),
            ("counter_regression", {(1, 2): (4, 4)}, {"query": 8}),
            ("counter_regression", stable, {"query": 6}),
            ("frontend_message_mismatch", stable, {"query": 9, "private-payload": 1}),
        ]
        for expected, after_threads, after_messages in cases:
            with self.subTest(expected=expected, after=after_messages):
                output = StringIO()
                pool = Mock()
                pool.submit.return_value.result.return_value = [30]
                before = {"messages": {"query": 7}, "workers": {},
                          "worker_elapsed_ns": {}, "admission": {}}
                after = {**before, "messages": after_messages}
                with (
                    patch("tools.pgwire_dispatch_diagnose.runtime_metrics",
                          side_effect=[before, after]),
                    patch("tools.pgwire_dispatch_diagnose.thread_switches",
                          side_effect=[stable, after_threads]),
                    patch("tools.pgwire_dispatch_diagnose.perf_counter_ns",
                          side_effect=[10, 50]),
                ):
                    passed = record_arm(output, {"protocol": "simple"}, lambda boundary: measure(
                        pool, [Mock()], "simple", 1, Path("/proc/fake/task"),
                        "http://127.0.0.1:8080/metrics", "fixture-token", boundary,
                    ))

                self.assertFalse(passed)
                self.assertNotIn("private-payload", output.getvalue())
                self.assertEqual(json.loads(output.getvalue()), {
                    "protocol": "simple", "phase": "observation_validation",
                    "measurement_start_ns": 10, "status": "failed", "error": expected,
                })
