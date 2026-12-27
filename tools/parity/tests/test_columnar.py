import contextlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest import mock

from psycopg import errors

from tools.parity import __main__ as command, columnar
from tools.parity.workloads.model import Query, Table, Workload


FIXTURES = (
    Workload("sales", (
        Table("sales_regions", "id INTEGER", ((1,),)),
        Table("sales_line", "id INTEGER", ((1,),), ("CREATE INDEX sales_idx ON sales_line(id)",)),
    ), (Query("sales_answer", "SELECT id FROM sales_line", ((1,),)),)),
    Workload("accounting", (
        Table("gl_posting", "id INTEGER", ((1,),), ("CREATE INDEX posting_idx ON gl_posting(id)",)),
    ), (Query("accounting_answer", "SELECT id FROM gl_posting", ((1,),)),)),
)


class FixtureCursor:
    """Expose layouts independently of the DDL and record statements by search path."""

    def __init__(self):
        self.schema = None
        self.statements = []
        self.layouts = {
            "parity_heap": [("sales_regions", 2), ("sales_line", 2), ("gl_posting", 2)],
            "parity_columnar": [("sales_regions", 2), ("sales_line", 9301), ("gl_posting", 9301)],
        }
        self.answers = {"parity_heap": [(1,)], "parity_columnar": [(1,)]}
        self.type_oids = {"parity_heap": 23, "parity_columnar": 23}
        self.plan_error = None

    def execute(self, statement, parameters=None):
        if not isinstance(statement, str):
            statement = statement.as_string()
        if statement.startswith("SET search_path TO "):
            self.schema = statement.split('"')[1]
        self.statements.append((self.schema, statement, parameters))
        if "FROM pg_catalog.pg_class" in statement:
            self.rows = self.layouts[parameters[0]]
        elif statement.startswith("EXPLAIN "):
            if self.plan_error is not None:
                raise self.plan_error
            self.rows = [(f"plan in {self.schema}",)]
        elif statement.startswith("SELECT id FROM "):
            self.rows = self.answers[self.schema]
            if isinstance(self.rows, Exception):
                raise self.rows
            self.pgresult = mock.Mock(nfields=1)
            self.pgresult.fname.return_value = b"id"
            self.pgresult.ftype.return_value = self.type_oids[self.schema]
            self.pgresult.fmod.return_value = -1
            self.pgresult.fsize.return_value = 4
            self.pgresult.fformat.return_value = 0

    def fetchall(self):
        return self.rows


class ColumnarTests(unittest.TestCase):
    # Refs #1864.
    def test_should_load_identical_fixtures_with_only_the_two_fact_layouts_changed(self):
        # Arrange
        cursor = FixtureCursor()

        # Act
        with mock.patch.object(columnar.perf, "workloads", return_value=FIXTURES) as workloads:
            result = columnar.check(cursor)

        # Assert
        workloads.assert_called_once_with((columnar.sales, columnar.accounting))
        self.assertTrue(result["pass"])
        self.assertEqual(set(result["queries"]), {"sales_answer", "accounting_answer"})
        self.assertEqual(result["arms"]["columnar"]["relam"], dict(cursor.layouts["parity_columnar"]))
        self.assertEqual(result["arms"]["heap"]["relam"], dict(cursor.layouts["parity_heap"]))
        statements = {
            schema: [(statement, params) for scoped, statement, params in cursor.statements
                     if scoped == schema and statement.startswith(("CREATE TABLE", "CREATE INDEX", "INSERT"))]
            for schema in cursor.layouts
        }
        heap_ddl = [statement for statement, _ in statements["parity_heap"] if statement.startswith("CREATE TABLE")]
        self.assertEqual(heap_ddl, [
            'CREATE TABLE "sales_regions" (id INTEGER)', 'CREATE TABLE "sales_line" (id INTEGER)',
            'CREATE TABLE "gl_posting" (id INTEGER)',
        ])
        self.assertEqual([statement for statement, _ in statements["parity_columnar"]
                          if statement.startswith("CREATE TABLE")],
                         [heap_ddl[0], heap_ddl[1] + " USING columnar", heap_ddl[2] + " USING columnar"])
        self.assertEqual(
            [(statement, params) for statement, params in statements["parity_heap"]
             if not statement.startswith("CREATE TABLE")],
            [(statement, params) for statement, params in statements["parity_columnar"]
             if not statement.startswith("CREATE TABLE")],
        )
        self.assertEqual(result["queries"]["sales_answer"]["arms"]["columnar"]["plan"],
                         {"kind": "planned", "lines": ["plan in parity_columnar"]})

    # Refs #1864.
    def test_should_reject_both_wrong_answers_and_a_descriptor_difference(self):
        # Arrange
        cursor = FixtureCursor()
        cursor.answers = dict.fromkeys(cursor.answers, [(2,)])
        cursor.type_oids["parity_columnar"] = 20

        # Act
        with mock.patch.object(columnar.perf, "workloads", return_value=FIXTURES):
            result = columnar.check(cursor)

        # Assert
        self.assertFalse(result["pass"])
        query = result["queries"]["sales_answer"]
        self.assertFalse(query["descriptors_match"])
        for arm in ("heap", "columnar"):
            self.assertEqual(query["arms"][arm]["row_difference"], "row 1, column 1: expected 1, got 2")

    # Refs #1864.
    def test_should_report_layout_and_sql_failures_without_counting_skipped_answers(self):
        # Arrange
        cursor = FixtureCursor()
        cursor.layouts["parity_columnar"][1] = ("sales_line", 2)
        cursor.answers["parity_heap"] = errors.UndefinedColumn("column is missing")

        # Act
        with mock.patch.object(columnar.perf, "workloads", return_value=FIXTURES):
            result = columnar.check(cursor)

        # Assert
        self.assertFalse(result["pass"])
        alternate = result["arms"]["columnar"]
        self.assertEqual(alternate["phase"], "layout")
        self.assertEqual(alternate["expected_relam"]["sales_line"], 9301)
        self.assertEqual(alternate["relam"]["sales_line"], 2)
        query = result["queries"]["sales_answer"]
        self.assertEqual(query["arms"]["heap"]["error"]["sqlstate"], "42703")
        self.assertEqual(query["arms"]["columnar"]["status"], "not_run")
        self.assertIsNone(query["descriptors_match"])

    # Refs #1864.
    def test_should_record_unavailable_plans_after_successful_answer_checks(self):
        # Arrange
        cursor = FixtureCursor()
        cursor.plan_error = errors.FeatureNotSupported("cannot explain")

        # Act
        with mock.patch.object(columnar.perf, "workloads", return_value=FIXTURES):
            result = columnar.check(cursor)

        # Assert
        self.assertTrue(result["pass"])
        plan = result["queries"]["sales_answer"]["arms"]["heap"]["plan"]
        self.assertEqual(plan["kind"], "unavailable")
        self.assertEqual(plan["error"]["sqlstate"], "0A000")


class ColumnarCommandTests(unittest.TestCase):
    def run_command(self, folder, start):
        argv = ["tools.parity", "--columnar-correctness", "--cassie-image", "image", "--output", folder]
        image = [{"Id": "image-id", "Architecture": "amd64",
                  "Config": {"Labels": {"org.opencontainers.image.revision": "image-head"}}}]
        with mock.patch("sys.argv", argv), contextlib.redirect_stdout(io.StringIO()), \
                mock.patch.object(command, "docker", return_value=json.dumps(image)) as docker, \
                mock.patch.object(command, "git", return_value="harness-head"), \
                mock.patch.object(command, "start", start):
            status = command.main()
        docker.assert_called_once_with("image", "inspect", "image")
        reports = {path.name: json.loads(path.read_text()) for path in Path(folder).iterdir()}
        self.assertEqual(set(reports), {"columnar-correctness.json"})
        return status, reports["columnar-correctness.json"]

    # Refs #1864.
    def test_should_start_only_one_cassie_and_write_the_separate_report(self):
        # Arrange
        start = mock.Mock()
        start.return_value.connect.return_value = contextlib.nullcontext(start.connection)
        start.connection.cursor.return_value = contextlib.nullcontext(start.cursor)

        # Act
        with tempfile.TemporaryDirectory() as folder, \
                mock.patch.object(columnar, "check", return_value={"pass": True}) as check:
            status, report = self.run_command(folder, start)

        # Assert
        self.assertEqual(status, 0)
        start.assert_called_once_with(mock.ANY, "cassie", "image-id", command.PROFILE)
        check.assert_called_once_with(start.cursor)
        self.assertEqual(report["cassie_image_id"], "image-id")
        self.assertEqual(report["cassie_image_revision"], "image-head")
        self.assertTrue(report["pass"])

    # Refs #1864.
    def test_should_write_a_failed_report_when_cassie_cannot_start(self):
        # Arrange
        start = mock.Mock(side_effect=RuntimeError("Cassie failed to start"))

        # Act
        with tempfile.TemporaryDirectory() as folder:
            status, report = self.run_command(folder, start)

        # Assert
        self.assertEqual(status, 1)
        self.assertFalse(report["pass"])
        self.assertIn("Cassie failed to start", report["setup_error"]["message"])


if __name__ == "__main__":
    unittest.main()
