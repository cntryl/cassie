"""Controls for the relational and graph RBAC correctness supplement."""

from decimal import Decimal
import json
from pathlib import Path
import tempfile
from unittest import TestCase
from unittest.mock import Mock, patch

from psycopg import ProgrammingError

from tools.parity import rbac_graph
from tools.parity.workloads import rbac


class RbacGraphTests(TestCase):
    def test_maps_all_five_registered_queries_to_graph_queries(self):
        queries = rbac.build(1, 42).queries
        variants = rbac_graph.graph_queries()
        self.assertEqual(set(variants), {query.name for query in queries})
        self.assertIn("u.id = 1500", variants["user_without_membership"])
        self.assertIn("p.id = 384", variants["permission_ungranted"])
        self.assertIn("<-[IS access_grant]-", variants["users_with_permission"])

    def test_uses_one_fixture_and_preserves_both_ordered_answers(self):
        workload = rbac.build(1, 42)
        cursor = Mock()
        cursor.fetchall.side_effect = [
            list(query.expected) for query in workload.queries for _ in range(2)
        ]
        with patch.object(rbac_graph, "load") as load:
            report = rbac_graph.check(cursor)

        self.assertTrue(report["pass"])
        load.assert_called_once_with(cursor, workload, analyze=False)
        self.assertEqual(cursor.execute.call_count, 11)
        self.assertEqual(report["cases"]["users_with_permission"]["arms"]["graph"]["rows"],
                         list(workload.queries[-1].expected))

    def test_keeps_relational_evidence_when_graph_creation_fails(self):
        workload = rbac.build(1, 42)
        cursor = Mock()
        cursor.execute.side_effect = [ProgrammingError("graph setup refused"), *([None] * 5)]
        cursor.fetchall.side_effect = [list(query.expected) for query in workload.queries]
        with patch.object(rbac_graph, "load"):
            report = rbac_graph.check(cursor)

        self.assertFalse(report["pass"])
        self.assertEqual(report["setup"]["graph"]["status"], "setup_error")
        self.assertEqual(report["cases"]["permission_granted"]["arms"]["graph"]["status"], "not_run")
        self.assertEqual(report["cases"]["permission_granted"]["arms"]["relational"]["status"], "pass")


    def test_writes_mismatched_values_outside_the_json_native_types(self):
        mismatch = {"pass": False, "cases": {"permission_granted": {"arms": {
            "graph": {"status": "mismatch", "rows": [(Decimal("1.25"), "grant")]},
        }}}}
        with tempfile.TemporaryDirectory() as directory:
            report = Path(directory) / "graph.json"
            with (
                patch("sys.argv", ["rbac_graph", "--cassie-image", "image", "--output", str(report)]),
                patch.object(rbac_graph, "git", return_value="revision"),
                patch.object(rbac_graph, "docker", return_value=(
                    '[{"Id":"image-id","Config":{},"Architecture":"arm64"}]'
                )),
                patch.object(rbac_graph, "start"),
                patch.object(rbac_graph, "check", return_value=mismatch),
            ):
                result = rbac_graph.main()
            receipt = json.loads(report.read_text())

        self.assertEqual(result, 1)
        self.assertEqual(receipt["cases"]["permission_granted"]["arms"]["graph"]["rows"],
                         [["1.25", "grant"]])
