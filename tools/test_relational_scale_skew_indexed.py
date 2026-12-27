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
