"""Deterministic controls for the controlled projection plan-cache probe."""

from itertools import chain, repeat
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import MagicMock, Mock, patch

from psycopg import OperationalError

from tools.parity import plan_cache_qualification as probe


class PlanCacheQualificationTests(TestCase):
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
        def start_with_failed_cleanup(stack, *_):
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
                patch.object(probe, "run_cycles", return_value={"pass": True, "cycles": [{"id": 1}]}),
            ):
                result = probe.main()
            report = json.loads(output.read_text())

        self.assertEqual(result, 1)
        self.assertFalse(report["pass"])
        self.assertEqual(report["cycles"], [{"id": 1}])
        self.assertIn("container cleanup failed", report["setup_or_transport_error"]["message"])
