from decimal import Decimal
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

from psycopg.errors import QueryCanceled

from tools.parity import docker as parity_docker, rbac_cassie_pair, rbac_phases
from tools.parity.docker import Limits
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
    def test_should_require_two_distinct_full_cassie_revisions(self):
        # Arrange
        base, candidate = "a" * 40, "b" * 40

        # Act / Assert
        self.assertEqual(rbac_cassie_pair.revisions(base, candidate),
                         {"control": base, "candidate": candidate})
        for control, proposed in ((base[:12], candidate), (base, ""), (base, base), ("main", candidate)):
            with self.subTest(control=control, candidate=proposed), self.assertRaises(ValueError):
                rbac_cassie_pair.revisions(control, proposed)

    def test_should_reject_different_locked_dependencies_before_building(self):
        # Arrange
        expected = rbac_cassie_pair.revisions("a" * 40, "b" * 40)
        sources = [{"sha256": {"Cargo.lock": key}} for key in ("control", "candidate")]

        # Act
        with (TemporaryDirectory() as directory,
              patch.object(rbac_cassie_pair, "git", return_value="harness"),
              patch.object(rbac_cassie_pair, "source_identity", side_effect=sources),
              patch.object(rbac_cassie_pair, "build_image") as build):
            output = Path(directory)
            status = rbac_cassie_pair.run(expected, output, Limits("fixture", "2", 4096, 256))
            result = json.loads((output / "rbac-cassie-pair.json").read_text())

        # Assert
        build.assert_not_called()
        self.assertEqual(status, 1)
        self.assertEqual(result["stage"], "check_locked_dependencies")
        self.assertEqual(list(result["sources"].values()), sources)

    def test_should_alternate_checked_cassie_requests_and_capture_both_counter_sets(self):
        # Arrange
        log = []
        order = ("control", "candidate")
        query = Query("q", "SELECT 1", ((1,),))
        cursors = {side: FakeCursor(log, side, "prepared") for side in order}
        before = self.counters({}, {"pgwire_auth": 1})
        after = self.counters({message: 2 for message in rbac_phases.FRONTEND["prepared"]},
                              {"pgwire_auth": 1, **self.prepared_workers(2)})
        metrics = {side: Mock(side_effect=[before, after]) for side in order}

        # Act
        with (patch("tools.parity.perf.WARMUPS", 0),
              patch.object(rbac_phases, "settled_wire_snapshot") as wire_snapshot):
            result = rbac_phases.measure_paired_batch(cursors, query, "prepared", order, metrics, 2)

        # Assert
        wire_snapshot.assert_not_called()
        self.assertNotIn("wire_cycle_mean_ns", result)
        self.assertEqual(result["status"], "complete")
        self.assertEqual([pair["engine_order"] for pair in result["pairs"]], [order, order[::-1]])
        self.assertEqual(log, [(side, "prepared", {"prepare": True}) for side in order + order[::-1]])
        self.assertEqual(set(result["client_latency_ms"]), set(order))
        for side in order:
            self.assertEqual(result["pgwire"][side]["delta"]["frontend_messages"],
                             {"bind": 2, "describe": 2, "execute": 2, "sync": 2})
            self.assertEqual(metrics[side].call_count, 2)

    def test_should_retain_both_cassie_sides_when_candidate_prepared_counters_fail(self):
        # Arrange
        order = ("control", "candidate")
        query = Query("q", "SELECT 1", ((1,),))
        cursors = {side: FakeCursor([], side, "prepared") for side in order}
        workers = {"pgwire_auth": 1, **self.prepared_workers(1)}
        before = self.counters({}, {"pgwire_auth": 1})
        messages = dict.fromkeys(rbac_phases.FRONTEND["prepared"], 1)
        metrics = {
            "control": Mock(side_effect=[before, self.counters(messages, workers)]),
            "candidate": Mock(side_effect=[before, self.counters({**messages, "parse": 1}, workers)]),
        }

        # Act
        with patch("tools.parity.perf.WARMUPS", 0):
            result = rbac_phases.measure_paired_batch(cursors, query, "prepared", order, metrics, 1)

        # Assert
        self.assertEqual((result["status"], result["stage"], result["engine"]),
                         ("diagnostic_error", "counter_validation", "candidate"))
        self.assertEqual(set(result["pairs"][0]["ms"]), set(order))
        self.assertEqual(result["pgwire"]["control"]["delta"]["frontend_messages"], messages)
        self.assertEqual(result["pgwire"]["candidate"]["delta"]["frontend_messages"]["parse"], 1)

    def test_should_build_worker_observations_from_a_distinct_labeled_recipe(self):
        original = "RUN cargo build --release --locked --bin cassie\n"
        invocations = []

        def record_build(*args, **_):
            recipe = Path(args[2]).read_text(encoding="utf-8") if "--file" in args else None
            invocations.append((args, recipe))

        with patch.object(parity_docker, "git", side_effect=["", "rev", "", "rev"]), \
             patch.object(parity_docker.Path, "read_text", autospec=True,
                          side_effect=lambda path, **_: original if path == Path("Dockerfile")
                          else path.read_bytes().decode()), \
             patch.object(parity_docker, "docker", side_effect=record_build):
            baseline = parity_docker.build_cassie()
            observed = parity_docker.build_cassie(observe_pgwire_workers=True)

        self.assertEqual(baseline, "cassie-parity:rev")
        self.assertEqual(observed, "cassie-parity-observed:rev")
        self.assertIsNone(invocations[0][1])
        self.assertEqual(invocations[1][1],
                         "RUN cargo build --release --locked --bin cassie --features replay-benchmark-observation\n")
        self.assertIn(f"{parity_docker.WORKER_OBSERVATION_LABEL}=true", invocations[1][0])

    def test_should_check_observed_worker_phases_against_completed_boundaries(self):
        def counters(requests, cleanup_ns):
            snapshot = self.counters({"query": requests}, {"pgwire_simple_query": requests})
            snapshot.update(
                plan_cache={"hits": requests, "misses": 1, "entries": 1},
                query_cache={"l1_hits": requests, "l1_misses": 1, "l2_hits": 0, "l2_misses": 1,
                             "candidate_promotions": 0},
                execution_result_cache={"hits": 0},
            )
            snapshot["pgwire"]["worker_observations"] = {"pgwire_simple_query": {
                "workers": requests,
                "workers_without_observation": 0,
                "dispatch_to_start_elapsed_ns": requests * 15,
                "operation_elapsed_ns": requests * 250,
                "cleanup_elapsed_ns": cleanup_ns,
            }}
            return rbac_phases.snapshot(lambda: snapshot)

        before, after = counters(2, 40), counters(4, 65)
        pgwire = {"before": before, "after": after, "delta": rbac_phases.counter_delta(before, after)}

        rbac_phases.validate_counters(pgwire, "simple", 2)
        self.assertEqual(pgwire["delta"]["worker_observations"]["pgwire_simple_query"], {
            "workers": 2, "workers_without_observation": 0, "dispatch_to_start_elapsed_ns": 30,
            "operation_elapsed_ns": 500, "cleanup_elapsed_ns": 25,
        })
        self.assertEqual(pgwire["delta"]["cache_observations"]["counters"]["plan_cache.hits"], 2)
        pgwire["delta"]["worker_observations"]["pgwire_simple_query"]["workers"] = 1
        with self.assertRaisesRegex(rbac_phases.CounterFault, "worker observation count"):
            rbac_phases.validate_counters(pgwire, "simple", 2)
        with self.assertRaisesRegex(rbac_phases.CounterFault, "worker observations changed availability"):
            rbac_phases.counter_delta(before, {key: value for key, value in after.items()
                                               if key != "worker_observations"})

    def test_should_bracket_the_observed_wire_cycle_outside_checked_requests(self):
        def counts(started, completed):
            raw = self.counters({"query": started}, {"pgwire_auth": 1, "pgwire_simple_query": started})
            empty = dict.fromkeys(rbac_phases.WIRE_FIELDS, 0)
            raw["pgwire"][rbac_phases.WIRE_CYCLE_COUNTER] = {
                "simple": {**empty, "started": started, "completed": completed,
                           "decode_to_worker_return_ns": completed * 10,
                           "worker_return_to_delivery_ns": completed * 3,
                           "delivery_to_ready_write_ns": completed * 2,
                           "ready_write_to_flush_ns": completed,
                           "decode_to_ready_flush_ns": completed * 16},
                "prepared": empty,
            }
            return raw

        # Arrange
        log = []
        order = ("postgres", "cassie")
        query = Query("q", "SELECT 1", ((1,),))
        cursors = {side: FakeCursor(log, side, "simple") for side in order}
        snapshots = iter((counts(0, 0), counts(1, 1), counts(2, 1), counts(2, 2)))

        def metrics():
            log.append("metrics")
            return next(snapshots)

        # Act
        with patch("tools.parity.perf.WARMUPS", 1):
            result = rbac_phases.measure_batch(cursors, query, "simple", order, metrics, 1,
                                               observe_wire_cycles=True)

        # Assert
        self.assertEqual(result["status"], "complete")
        self.assertEqual(log, ["metrics", ("postgres", "simple", {}), ("cassie", "simple", {}),
                               "metrics", ("postgres", "simple", {}), ("cassie", "simple", {}),
                               "metrics", "metrics"])
        cycle = result["cassie_pgwire"]["delta"][rbac_phases.WIRE_CYCLE_COUNTER]["simple"]
        self.assertEqual(cycle["completed"], 1)
        self.assertEqual(result["wire_cycle_mean_ns"]["worker_return_to_delivery_ns"], 3)

    def test_should_reject_missing_wire_cycle_completion(self):
        # Arrange
        cycles = {"simple": {
            "started": 2, "completed": 1, "incomplete": 1,
            "decode_to_worker_return_ns": 10, "worker_return_to_delivery_ns": 2,
            "delivery_to_ready_write_ns": 1, "ready_write_to_flush_ns": 3,
            "decode_to_ready_flush_ns": 16, "frontend_buffered_reads": 0,
            "frontend_buffered_elapsed_ns": 0, "frontend_pending_reads": 0,
            "frontend_pending_elapsed_ns": 0,
        }}

        # Act
        with self.assertRaises(rbac_phases.CounterFault) as fault:
            rbac_phases.validate_wire_cycles(cycles, "simple", 2)

        # Assert
        self.assertIn("wire cycle completion", str(fault.exception))

    def test_should_accept_nested_frontend_waits_in_prepared_cycles(self):
        # Arrange
        cycles = {"prepared": {
            "started": 2, "completed": 2, "incomplete": 0,
            "decode_to_worker_return_ns": 100, "worker_return_to_delivery_ns": 13,
            "delivery_to_ready_write_ns": 8, "ready_write_to_flush_ns": 6,
            "decode_to_ready_flush_ns": 127, "frontend_buffered_reads": 11,
            "frontend_buffered_elapsed_ns": 7, "frontend_pending_reads": 1,
            "frontend_pending_elapsed_ns": 3,
        }}

        # Act
        validated = rbac_phases.validate_wire_cycles(cycles, "prepared", 2)

        # Assert
        self.assertIsNone(validated)

    def test_should_read_wire_counters_after_the_final_flush_is_published(self):
        def current(completed):
            raw = self.counters({})
            empty = dict.fromkeys(rbac_phases.WIRE_FIELDS, 0)
            raw["pgwire"]["wire_cycle_observations"] = {
                "simple": empty,
                "prepared": {**empty, "started": 2, "completed": completed},
            }
            return raw

        # Arrange
        metrics = Mock(side_effect=[current(1), current(2)])

        # Act
        observed = rbac_phases.settled_wire_snapshot(metrics, ("prepared", 2))

        # Assert
        self.assertEqual(metrics.call_count, 2)
        self.assertEqual(observed["wire_cycle_observations"]["prepared"]["completed"], 2)

    @staticmethod
    def counters(messages, started=None, *, completed=None, errors=None, join_failed=None):
        started = started or {}
        return {"pgwire": {
            "messages_total": messages,
            "blocking_started_total": started,
            "blocking_completed_total": started if completed is None else completed,
            "blocking_error_total": errors or {},
            "blocking_join_failed_total": join_failed or {},
            "blocking_elapsed_ms_total": dict.fromkeys(started, 0),
        }}

    @staticmethod
    def prepared_workers(count):
        return {"pgwire_bind_plan": count, "pgwire_extended_query": count}

    def test_should_bracket_checked_warmed_pairs_and_preserve_zero_whole_ms_counters(self):
        # Arrange
        log = []
        order = ("postgres", "cassie")
        cursors = {engine: FakeCursor(log, engine, "prepared") for engine in order}
        query = Query("q", "SELECT 1", ((1,),))
        before = self.counters({"parse": 1, "bind": 1, "describe": 1, "execute": 1, "sync": 2},
                               self.prepared_workers(1))
        after = self.counters({"parse": 1, "bind": 3, "describe": 3, "execute": 3, "sync": 4},
                              self.prepared_workers(3))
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
        before = self.counters({})
        reparse = self.counters({"parse": 1, "bind": 1, "describe": 1, "execute": 1, "sync": 1},
                                self.prepared_workers(1))
        cursors = {engine: FakeCursor([], engine, "prepared") for engine in order}

        # Act
        with patch("tools.parity.perf.WARMUPS", 0):
            unexpected_parse = rbac_phases.measure_batch(
                cursors, query, "prepared", order, Mock(side_effect=[before, reparse]), 1,
            )
            with patch.object(cursors["cassie"], "fetchall", return_value=[("unexpected-test-value",)]):
                wrong_answer = rbac_phases.measure_batch(
                    cursors, query, "prepared", order, Mock(return_value=before), 1,
                )

        # Assert
        self.assertEqual(unexpected_parse["status"], "diagnostic_error")
        self.assertEqual(unexpected_parse["cassie_pgwire"]["delta"]["frontend_messages"]["parse"], 1)
        self.assertEqual(wrong_answer["status"], "answer_mismatch")
        self.assertEqual(wrong_answer["engine"], "cassie")
        self.assertEqual(wrong_answer["error"], {"type": "WorkloadAnswerMismatch"})
        self.assertNotIn("unexpected-test-value", json.dumps(wrong_answer))
        self.assertEqual(set(wrong_answer["pairs"][0]["ms"]), {"postgres"})

    def test_should_reject_missing_counter_maps_and_decreasing_counters(self):
        # Arrange
        before = rbac_phases.snapshot(lambda: self.counters({"query": 5}, {"pgwire_simple_query": 2}))
        after = rbac_phases.snapshot(lambda: self.counters({"query": 6}, {"pgwire_simple_query": 1}))

        # Act / Assert
        with self.assertRaisesRegex(RuntimeError, "missing pgwire counter map"):
            rbac_phases.snapshot(lambda: {"pgwire": {"messages_total": {}}})
        with self.assertRaisesRegex(RuntimeError, "pgwire counter regressed"):
            rbac_phases.counter_delta(before, after)

    def test_should_reject_a_batch_when_the_recorder_was_never_observed(self):
        # Arrange
        order = ("postgres", "cassie")
        query = Query("q", "SELECT 1", ((1,),))
        cursors = {engine: FakeCursor([], engine, "simple") for engine in order}
        measurements = [self.counters({}), self.counters({"query": 1})]

        # Act
        with patch("tools.parity.perf.WARMUPS", 0):
            result = rbac_phases.measure_batch(cursors, query, "simple", order, Mock(side_effect=measurements), 1)

        # Assert
        self.assertEqual(result["status"], "diagnostic_error")
        self.assertEqual(result["stage"], "counter_validation")
        self.assertEqual(result["cassie_pgwire"]["delta"]["frontend_messages"], {"query": 1})

    def test_should_report_an_empty_worker_delta_when_warmup_proved_the_recorder(self):
        # Arrange
        order = ("postgres", "cassie")
        query = Query("q", "SELECT 1", ((1,),))
        cursors = {engine: FakeCursor([], engine, "simple") for engine in order}
        seeded = {"pgwire_auth": 1}
        measurements = [self.counters({}, seeded), self.counters({"query": 1}, seeded)]

        # Act
        with patch("tools.parity.perf.WARMUPS", 0):
            result = rbac_phases.measure_batch(cursors, query, "simple", order, Mock(side_effect=measurements), 1)

        # Assert
        self.assertEqual(result["status"], "complete")
        self.assertEqual(result["cassie_pgwire"]["delta"]["operations"], {})

    def test_should_reject_incomplete_or_failed_blocking_observations(self):
        # Arrange
        order = ("postgres", "cassie")
        query = Query("q", "SELECT 1", ((1,),))
        cursors = {engine: FakeCursor([], engine, "simple") for engine in order}
        seeded = {"pgwire_auth": 1}
        expected = {**seeded, "pgwire_simple_query": 1}
        before = self.counters({}, seeded)
        incomplete = self.counters({"query": 1}, expected)
        del incomplete["pgwire"]["blocking_elapsed_ms_total"]["pgwire_simple_query"]
        for after in (
            self.counters({"query": 1}, expected, completed=seeded),
            self.counters({"query": 1}, expected, errors={"pgwire_simple_query": 1}),
            self.counters({"query": 1}, expected, join_failed={"pgwire_copy_parse": 1}),
            incomplete,
        ):
            with self.subTest(after=after), patch("tools.parity.perf.WARMUPS", 0):
                # Act
                result = rbac_phases.measure_batch(
                    cursors, query, "simple", order, Mock(side_effect=[before, after]), 1,
                )

                # Assert
                self.assertEqual(result["status"], "diagnostic_error")
                self.assertEqual(result["stage"], "counter_validation")
                self.assertEqual(result["cassie_pgwire"]["delta"]["frontend_messages"], {"query": 1})

    def test_should_keep_driver_and_setup_messages_out_of_receipts(self):
        # Arrange
        order = ("postgres", "cassie")
        query = Query("q", "SELECT 1", ((1,),))
        cursors = {engine: FakeCursor([], engine, "simple") for engine in order}
        metrics = Mock(return_value=self.counters({}))
        connection_text = "postgresql://root:test-secret@localhost/postgres"
        image = {
            "id": "fixture",
            "os": "linux",
            "architecture": "arm64",
            "worker_observations": True,
        }
        fail_start = Mock(side_effect=RuntimeError(connection_text))

        # Act
        with patch("tools.parity.perf.WARMUPS", 0):
            with patch.object(cursors["cassie"], "execute", side_effect=QueryCanceled(connection_text)):
                query_failure = rbac_phases.measure_batch(cursors, query, "simple", order, metrics, 1)
            with patch.object(cursors["cassie"], "execute", side_effect=AssertionError(connection_text)):
                assertion_failure = rbac_phases.measure_batch(cursors, query, "simple", order, metrics, 1)
        with (TemporaryDirectory() as directory,
              patch.object(rbac_phases, "git", return_value="revision"),
              patch.object(rbac_phases, "docker"),
              patch.object(rbac_phases, "image_identity", return_value=image)):
            output = Path(directory)
            status = rbac_phases.run("image", output, Limits("fixture", "2", 4096, 256), fail_start)
            setup = json.loads((output / "rbac-phases.json").read_text())

        # Assert
        self.assertEqual(query_failure["status"], "query_error")
        self.assertEqual(query_failure["error"], {"type": "QueryCanceled", "sqlstate": "57014"})
        self.assertEqual(assertion_failure["status"], "diagnostic_error")
        self.assertEqual(assertion_failure["error"], {"type": "AssertionError"})
        self.assertEqual(status, 1)
        self.assertEqual(setup["trials"][0]["stage"], "start_servers")
        self.assertEqual(setup["trials"][0]["setup_or_transport_error"], {"type": "RuntimeError"})
        self.assertNotIn("test-secret", json.dumps(setup))


if __name__ == "__main__":
    unittest.main()
