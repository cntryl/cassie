import contextlib
import csv
import dataclasses
import io
import json
from pathlib import Path
import queue
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

from psycopg import errors, pq
from psycopg._queries import PostgresQuery

from tools.parity import __main__ as command
from tools.parity import writes
from tools.parity.write_cases import (CASES, CHECKPOINT, LINE, MIN_SAMPLES, Case, Copy, Patch, Put, Remove,
                                      Statement, expected)
from tools.parity.workloads import sales

FULL_PAIRS = 100
EXISTING = {row[0]: row for row in next(t for t in sales.build(1, 42).tables if t.name == LINE).rows}
BY_NAME = {case.name: case for case in CASES}


def effects(case, connection=0, pairs=FULL_PAIRS):
    for number in range(case.warmups + case.samples(pairs)):
        yield from case.request(connection, number).effects


def trial(cassie, off, on, problems=None):
    return {"samples": {"cassie": cassie, "postgres_off": off, "postgres_default": on},
            "problems": problems or {}}


class Stand:
    """A connection stand-in that records what happens, and in which order.

    It offers both ways of sending: psycopg's cursor, which converts Python
    values inside the call, and the libpq calls, which take ready bytes.
    """

    def __init__(self, rows, refuse=False):
        self.events, self.refuse = [], refuse
        self.rows = self.rowcount = rows
        self.pgconn = self.connection = self
        self.nonblocking = 1
        self.pending = []

    def __enter__(self):
        return self

    def __exit__(self, *exception):
        return False

    def cursor(self):
        return self

    def execute(self, sql, params=None, prepare=None):
        if sql.startswith("SET search_path"):
            return self
        if params is not None:
            if self.refuse:
                raise errors.FeatureNotSupported("nope")
            self.events.append("convert")
        self.events.append("send")
        return self

    @contextlib.contextmanager
    def copy(self, sql):
        self.events.append("send")
        yield SimpleNamespace(write=lambda data: self.events.append("convert"))

    def result(self, status):
        return mock.Mock(status=status, command_tuples=self.rows, error_field=lambda field: b"0A000",
                         get_error_message=lambda encoding: "nope")

    def prepare(self, name, command, param_types=None):
        return self.result(pq.ExecStatus.COMMAND_OK)

    def exec_(self, command):
        self.events.append("send")
        if command.startswith(b"COPY"):
            self.pending = [self.result(pq.ExecStatus.COMMAND_OK)]
            return self.result(pq.ExecStatus.COPY_IN)
        return self.result(pq.ExecStatus.COMMAND_OK)

    def exec_prepared(self, name, values, formats=None, result_format=0):
        assert all(isinstance(value, (bytes, bytearray, memoryview)) for value in values), "values were not converted"
        self.events.append("send")
        return self.result(pq.ExecStatus.FATAL_ERROR if self.refuse else pq.ExecStatus.COMMAND_OK)

    def put_copy_data(self, data):
        assert isinstance(data, bytes), "COPY data was not encoded"
        return 1

    def put_copy_end(self, error=None):
        return 1

    def get_result(self):
        return self.pending.pop() if self.pending else None

    def drive(self, case, samples):
        """Run one connection of `case` against this stand-in, recording clock, conversions and builds."""
        convert, build = PostgresQuery.convert, Case.request

        def converted(query, sql, params):
            if params is not None:
                self.events.append("convert")
            return convert(query, sql, params)

        def built(case, connection, number):
            self.events.append("build")
            return build(case, connection, number)

        with mock.patch.object(writes.Connection, "connect", return_value=self), \
                mock.patch.object(writes, "perf_counter_ns", lambda: self.events.append("clock") or 0), \
                mock.patch.object(PostgresQuery, "convert", converted), \
                mock.patch.object(Case, "request", built):
            return writes.drive("", writes.ARMS[0], "schema", case, 0, samples)


def small(name):
    """A case of each kind of exchange, with few rows and one warm-up."""
    case = BY_NAME[name]
    return dataclasses.replace(case, rows=min(case.rows, 3), warmups=1)


KINDS = ("event_1_connection", "insert_100_rows", "copy_10000_rows")


class CaseTests(unittest.TestCase):
    def test_should_define_every_write_case_of_the_issue(self):
        # Arrange
        expected_shapes = {
            "event_1_connection": (1, 1, False),
            "insert_1_row": (1, 1, False),
            "update_by_key": (1, 1, False),
            "delete_by_key": (1, 1, False),
            "upsert_1_row": (1, 1, False),
            "upsert_100_rows": (100, 1, False),
            "insert_100_rows": (100, 1, False),
            "insert_1000_rows": (1000, 1, False),
            "copy_10000_rows": (10000, 1, False),
            "update_from_100_keys": (100, 1, False),
            "event_4_connections_one_table": (1, 4, False),
            "event_4_connections_separate_tables": (1, 4, True),
            "event_8_connections_one_table": (1, 8, False),
            "event_8_connections_separate_tables": (1, 8, True),
        }

        # Act
        shapes = {case.name: (case.rows, case.connections, case.separate_tables) for case in CASES}

        # Assert
        self.assertEqual(shapes, expected_shapes)

    def test_should_take_enough_samples_for_a_p95_in_quick_and_full_runs(self):
        # Arrange
        quick_pairs = 20

        # Act
        counts = [case.samples(pairs) for case in CASES for pairs in (quick_pairs, FULL_PAIRS)]

        # Assert
        self.assertGreaterEqual(MIN_SAMPLES, 20)
        self.assertGreaterEqual(min(counts), MIN_SAMPLES)
        self.assertEqual(BY_NAME["insert_1_row"].samples(FULL_PAIRS), FULL_PAIRS)

    def test_should_bind_one_parameter_for_every_placeholder(self):
        # Arrange
        requests = [case.request(connection, number) for case in CASES
                    for connection in (0, case.connections - 1) for number in (0, case.warmups)]

        # Act
        statements = [step for request in requests for step in request.steps if isinstance(step, Statement)]

        # Assert
        self.assertTrue(statements)
        for statement in statements:
            self.assertEqual(statement.sql.count("%s"), len(statement.params), statement.sql[:80])
            self.assertEqual(statement.prepare, bool(statement.params), statement.sql[:80])

    def test_should_send_one_event_as_five_exchanges_that_advance_its_own_checkpoint(self):
        # Arrange
        case = BY_NAME["event_4_connections_one_table"]

        # Act
        request = case.request(connection=2, number=6)

        # Assert
        words = [step.sql.split()[0] for step in request.steps]
        self.assertEqual(words, ["BEGIN", "SET", "INSERT", "UPDATE", "COMMIT"])
        self.assertEqual(request.steps[1].sql, "SET LOCAL cassie.projection_write_mode = 'replayable'")
        self.assertEqual([step.rows for step in request.steps], [None, None, 1, 1, None])
        self.assertIn(Patch(CHECKPOINT, 2, ((1, 7),)), request.effects)

    def test_should_never_reuse_a_key_it_inserts_and_only_touch_each_existing_key_once(self):
        # Arrange
        cases = [case for case in CASES if case.name != "copy_10000_rows"]

        for case in cases:
            with self.subTest(case.name):
                # Act
                writes_seen = [effect for connection in range(case.connections)
                               for effect in effects(case, connection) if effect.table == LINE]
                keys = [effect.row[0] if isinstance(effect, Put) else effect.key for effect in writes_seen]

                # Assert
                self.assertEqual(len(keys), len(set(keys)))
                for effect in writes_seen:
                    if isinstance(effect, (Patch, Remove)):
                        self.assertIn(effect.key, EXISTING)

    def test_should_upsert_half_existing_and_half_new_rows(self):
        # Arrange
        case = BY_NAME["upsert_100_rows"]

        # Act
        rows = [effect.row for effect in case.request(0, 3).effects]

        # Assert
        self.assertEqual(sum(row[0] in EXISTING for row in rows), 50)
        self.assertEqual(sum(row[0] not in EXISTING for row in rows), 50)
        self.assertTrue(all(row != EXISTING[row[0]] for row in rows if row[0] in EXISTING))
        self.assertIn("ON CONFLICT (id) DO UPDATE SET", case.request(0, 3).steps[0].sql)

    def test_should_send_the_rows_it_expects_to_find(self):
        # Arrange
        insert = BY_NAME["insert_100_rows"].request(0, 1)
        load = BY_NAME["copy_10000_rows"].request(0, 1)

        # Act
        params = insert.steps[0].params
        inserted = [tuple(params[offset:offset + 9]) for offset in range(0, len(params), 9)]
        copy_step = load.steps[0]
        copied = [tuple(int(v) for v in record[:8]) + (record[8],)
                  for record in csv.reader(io.StringIO(copy_step.data))]

        # Assert
        self.assertEqual(inserted, [effect.row for effect in insert.effects])
        self.assertIsInstance(copy_step, Copy)
        self.assertIn("WITH (FORMAT csv)", copy_step.sql)
        self.assertEqual(copy_step.rows, 10000)
        self.assertEqual(copied, [effect.row for effect in load.effects])

    def test_should_work_out_the_rows_each_case_leaves_behind(self):
        # Arrange
        delete, update = BY_NAME["delete_by_key"], BY_NAME["update_from_100_keys"]
        events = BY_NAME["event_4_connections_separate_tables"]

        # Act
        deleted = expected(delete, 0, 25)
        updated = {row[0]: row for row in expected(update, 0, 25)[LINE]}
        third = expected(events, 2, 25)

        # Assert
        self.assertEqual(len(deleted[LINE]), len(EXISTING) - 25)
        changed = [key for key, row in updated.items() if row != EXISTING[key]]
        self.assertEqual(len(changed), 25 * 100)
        self.assertEqual(len(third[LINE]), len(EXISTING) + 25)
        self.assertEqual(third[CHECKPOINT], [(2, 25)])
        self.assertEqual(events.schemas, 4)
        self.assertEqual(BY_NAME["event_4_connections_one_table"].schemas, 1)
        self.assertEqual(expected(BY_NAME["event_4_connections_one_table"], 0, 25)[CHECKPOINT],
                         [(0, 25), (1, 25), (2, 25), (3, 25)])


class RunTests(unittest.TestCase):
    def test_should_reject_a_server_that_reports_another_row_count(self):
        # Arrange
        stand = Stand(rows=0)

        # Act
        with self.assertRaises(AssertionError) as raised:
            stand.drive(small("update_by_key"), samples=1)

        # Assert
        self.assertIn("reported 0 rows, expected 1", str(raised.exception))

    def test_should_name_the_sqlstate_of_a_refused_statement(self):
        # Arrange
        stand = Stand(rows=3, refuse=True)

        # Act
        with self.assertRaises(errors.Error) as raised:
            stand.drive(small("insert_100_rows"), samples=1)

        # Assert
        self.assertTrue(writes.describe(raised.exception).startswith("0A000: "))

    def test_should_not_convert_parameters_while_the_clock_runs(self):
        for name in KINDS:
            with self.subTest(name):
                # Arrange
                case = small(name)
                stand = Stand(rows=case.rows)

                # Act
                times = stand.drive(case, samples=2)
                marks = [index for index, event in enumerate(stand.events) if event == "clock"]
                windows = [stand.events[start + 1:stop] for start, stop in zip(marks[::2], marks[1::2])]

                # Assert
                self.assertEqual(len(times), 2)
                self.assertEqual(len(windows), case.warmups + 2)
                for window in windows:
                    self.assertIn("send", window)
                    self.assertNotIn("convert", window)

    def test_should_build_every_request_before_the_first_one_is_sent(self):
        for name in KINDS:
            with self.subTest(name):
                # Arrange
                case = small(name)
                stand = Stand(rows=case.rows)

                # Act
                stand.drive(case, samples=3)
                first_send = stand.events.index("send")

                # Assert
                self.assertEqual(stand.events[:first_send].count("build"), case.warmups + 3)
                self.assertNotIn("build", stand.events[first_send:])

    def test_should_stop_waiting_for_a_connection_that_ended_without_a_result(self):
        # Arrange
        dead = mock.Mock(exitcode=1)
        barrier, results = mock.Mock(), queue.Queue()

        # Act
        outcomes = writes._collect([dead], barrier, results)

        # Assert
        self.assertEqual(outcomes, [([], "a connection's process stopped without a result")])
        barrier.abort.assert_called_once()

    def test_should_report_missing_extra_and_changed_rows(self):
        # Arrange
        wanted = [(1, "a"), (2, "b")]

        # Act
        same = writes.row_problem(2, [(2, "b"), (1, "a")], wanted)
        extra = writes.row_problem(3, [(1, "a"), (2, "b")], wanted)
        missing = writes.row_problem(1, [(1, "a")], wanted)
        changed = writes.row_problem(2, [(1, "a"), (2, "c")], wanted)

        # Assert
        self.assertIsNone(same)
        self.assertEqual(extra, "expected 2 rows, got 3")
        self.assertEqual(missing, "expected 2 rows, got 1")
        self.assertEqual(changed, "row 2, column 2: expected 'b', got 'c'")

    def test_should_give_each_server_every_turn_over_three_trials(self):
        # Arrange
        trials = range(3)

        # Act
        orders = [writes.arm_order(number, case_index=5) for number in trials]

        # Assert
        for position in range(3):
            self.assertEqual({order[position].name for order in orders},
                             {"cassie", "postgres_off", "postgres_default"})


class ReportTests(unittest.TestCase):
    def test_should_pool_trials_and_divide_cassie_by_postgres(self):
        # Arrange
        trials = [trial([4.0] * 20, [1.0] * 20, [8.0] * 20), trial([4.0] * 20, [1.0] * 20, [8.0] * 20)]

        # Act
        result = writes.summarize(BY_NAME["insert_1_row"], trials)

        # Assert
        self.assertEqual((result["cassie"]["p50"], result["cassie"]["p95"]), (4.0, 4.0))
        off = result["postgres"]["synchronous_commit=off"]
        default = result["postgres"]["synchronous_commit=on (default)"]
        self.assertEqual((off["p50"], off["ratio_p50"], off["ratio_p95"]), (1.0, 4.0, 4.0))
        self.assertEqual((default["p50"], default["ratio_p50"], default["ratio_p95"]), (8.0, 0.5, 0.5))
        self.assertEqual(result["problems"], {})

    def test_should_give_no_cassie_numbers_or_ratio_when_cassie_fails_a_trial(self):
        # Arrange
        refused = trial([], [1.0] * 20, [8.0] * 20, {"cassie": "0A000: unsupported"})
        trials = [trial([4.0] * 20, [1.0] * 20, [8.0] * 20), refused]

        # Act
        result = writes.summarize(BY_NAME["insert_1_row"], trials)

        # Assert
        self.assertIsNone(result["cassie"])
        self.assertIsNone(result["postgres"]["synchronous_commit=off"]["ratio_p50"])
        self.assertEqual(result["problems"], {"cassie": "0A000: unsupported"})
        self.assertFalse(result["pass"])

    def test_should_name_the_postgres_setting_on_every_line_with_numbers(self):
        # Arrange
        results = {
            "insert_1_row": writes.summarize(BY_NAME["insert_1_row"],
                                             [trial([4.0] * 20, [1.0] * 20, [8.0] * 20)]),
            "update_by_key": writes.summarize(
                BY_NAME["update_by_key"],
                [trial([], [1.0] * 20, [8.0] * 20, {"cassie": "0A000: unsupported"})]),
        }

        # Act
        lines = writes.table(results).splitlines()

        # Assert
        rows = [line for line in lines if line.startswith(("insert_1_row", "update_by_key"))]
        self.assertEqual(len(rows), 4)
        self.assertEqual(sum("synchronous_commit=off" in line for line in rows), 2)
        self.assertEqual(sum("synchronous_commit=on (default)" in line for line in rows), 2)
        self.assertIn("4.00x", rows[0])
        self.assertIn("FAILED", rows[2])
        self.assertTrue(any("update_by_key: cassie: 0A000: unsupported" in line for line in lines))

    def test_should_not_let_write_cases_decide_parity(self):
        # Arrange
        slower = writes.summarize(BY_NAME["insert_1_row"], [trial([4.0] * 20, [1.0] * 20, [8.0] * 20)])

        # Act
        verdict = writes.passes({"insert_1_row": slower})

        # Assert
        self.assertFalse(writes.WRITES_DECIDE_PARITY)
        self.assertFalse(slower["pass"])
        self.assertTrue(verdict)

    def test_should_require_cassie_to_match_postgres_without_sync_once_writes_decide(self):
        # Arrange
        case = BY_NAME["insert_1_row"]
        faster_than_default_only = writes.summarize(case, [trial([4.0] * 20, [1.0] * 20, [8.0] * 20)])
        faster_than_off = writes.summarize(case, [trial([1.0] * 20, [2.0] * 20, [8.0] * 20)])

        # Act
        with mock.patch.object(writes, "WRITES_DECIDE_PARITY", True):
            slow = writes.passes({case.name: faster_than_default_only})
            fast = writes.passes({case.name: faster_than_off})

        # Assert
        self.assertFalse(slow)
        self.assertTrue(fast)

    def test_should_only_select_write_cases_in_a_writes_only_run(self):
        # Arrange
        argv = ["tools.parity", "--write-case", "insert_1_row"]
        errors = io.StringIO()

        # Act
        with mock.patch("sys.argv", argv), contextlib.redirect_stderr(errors), \
                mock.patch.object(command, "build_cassie") as build:
            with self.assertRaises(SystemExit):
                command.main()

        # Assert
        self.assertIn("--write-case needs --writes-only", errors.getvalue())
        build.assert_not_called()


class CommandTests(unittest.TestCase):
    """The command with its servers replaced; no Docker."""

    def run_command(self, results, *arguments, during_writes=None):
        reads = {"cpu2-mem4096": {"queries": {"cash_flow": {
            "postgres": {"p50": 2.0, "p95": 3.0}, "cassie": {"p50": 1.0, "p95": 2.0}, "pass": True}},
            "samples": []}}
        correct = {"pass": True, "corpus": {"cells": 1, "failures": []}, "workloads": []}
        output = io.StringIO()
        with tempfile.TemporaryDirectory() as folder, contextlib.redirect_stdout(output), \
                mock.patch("sys.argv", ["tools.parity", "--cassie-image", "x", "--output", folder, *arguments]), \
                mock.patch.multiple(command, docker=mock.DEFAULT, git=mock.MagicMock(return_value="head"),
                                    architecture=mock.MagicMock(return_value="amd64"),
                                    correctness=mock.MagicMock(return_value=correct),
                                    performance=mock.MagicMock(return_value=reads),
                                    write_comparison=mock.MagicMock(
                                        side_effect=lambda *a: during_writes() if during_writes else results)):
            status = command.main()
            reports = {path.name: json.loads(path.read_text()) for path in Path(folder).iterdir()}
        return status, reports, output.getvalue()

    def refused(self):
        return {"insert_1_row": writes.summarize(
            BY_NAME["insert_1_row"], [trial([], [1.0] * 20, [8.0] * 20, {"cassie": "0A000: unsupported"})])}

    def test_should_keep_the_read_result_when_a_write_case_fails(self):
        # Arrange
        results = self.refused()

        # Act
        status, reports, printed = self.run_command(results)

        # Assert
        self.assertEqual(status, 0)
        self.assertTrue(reports["report.json"]["parity"])
        self.assertEqual(reports["report.json"]["writes"]["insert_1_row"]["problems"],
                         {"cassie": "0A000: unsupported"})
        self.assertLess(printed.index("parity PASS"), printed.index("write case"))

    def test_should_not_report_parity_as_passed_before_the_write_cases_have_run(self):
        # Arrange
        interim = {}
        results = self.refused()

        def read_the_report():
            folder = Path(sys.argv[sys.argv.index("--output") + 1])
            interim.update(json.loads((folder / "report.json").read_text()))
            return results

        # Act
        status, reports, _ = self.run_command(results, during_writes=read_the_report)

        # Assert
        self.assertIsNot(interim.get("parity"), True)
        self.assertIn("performance", interim)
        self.assertTrue(reports["report.json"]["parity"])

    def test_should_fail_parity_on_a_failed_write_case_once_writes_decide(self):
        # Arrange
        results = self.refused()

        # Act
        with mock.patch.object(writes, "WRITES_DECIDE_PARITY", True):
            status, reports, printed = self.run_command(results)

        # Assert
        self.assertEqual(status, 1)
        self.assertFalse(reports["report.json"]["parity"])
        self.assertIn("parity FAIL", printed)

    def test_should_exit_with_failure_from_a_writes_only_run_with_a_failed_case(self):
        # Arrange
        results = self.refused()

        # Act
        status, reports, printed = self.run_command(results, "--writes-only")

        # Assert
        self.assertEqual(status, 1)
        self.assertEqual(list(reports), ["writes.json"])
        self.assertNotIn("parity PASS", printed)


if __name__ == "__main__":
    unittest.main()
