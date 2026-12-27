"""Focused fixture and independent oracle regressions for #1751."""

from itertools import islice, product
import unittest

from tools.relational_scale_skew import CASES, SCALES, Fanout, GroupReport, IndexedPage


class RelationalScaleSkewTests(unittest.TestCase):
    def test_should_keep_all_21_cases_at_each_frozen_scale(self):
        # Arrange
        selectivities = (1, 10, 50)

        # Act
        cases = CASES

        # Assert
        self.assertEqual(SCALES, (10_000, 100_000, 250_000))
        self.assertEqual(
            cases,
            tuple(IndexedPage(pct, limit) for pct, limit in product(selectivities, (20, 100, 500)))
            + tuple(GroupReport(pct, groups) for pct, groups in product(selectivities, (4, 64, 512)))
            + (Fanout(1), Fanout(16), Fanout(64)),
        )

    def test_should_order_page_ties_across_score_cycles_before_applying_limit(self):
        # Arrange
        case = IndexedPage(selectivity=1, limit=5)

        # Act
        fixture = case.fixture(2_003)
        rows = fixture.tables[0].rows()

        # Assert
        self.assertIs(iter(rows), rows)
        self.assertEqual(next(rows), ("000000", 0))
        self.assertEqual(next(islice(rows, 999, None)), ("001000", 0))
        self.assertEqual(next(fixture.tables[0].rows()), ("000000", 0))
        self.assertEqual(fixture.comparison, "postgres")
        self.assertEqual(fixture.parameters, (10, 5))
        self.assertEqual(fixture.query("cassie"), fixture.query("postgres"))
        self.assertIn("ORDER BY score, id LIMIT %s", fixture.query("postgres"))
        self.assertTrue(fixture.tables[0].ddl("cassie")[1].endswith("(score, id)"))
        self.assertEqual(
            fixture.expected,
            (("000000", 0), ("001000", 0), ("002000", 0), ("000001", 1), ("001001", 1)),
        )

    def test_should_wrap_group_labels_and_sum_only_matching_rows(self):
        # Arrange
        case = GroupReport(selectivity=1, group_count=4)

        # Act
        fixture = case.fixture(1_003)
        table, = fixture.tables

        # Assert
        self.assertEqual(next(islice(table.rows(), 1_000, None)), ("001000", 0, "001", 1000))
        self.assertEqual(fixture.comparison, "duckdb")
        self.assertEqual(fixture.parameters, (10,))
        self.assertTrue(table.ddl("cassie")[0].endswith(" USING columnar"))
        self.assertEqual(table.ddl("duckdb")[0] + " USING columnar", table.ddl("cassie")[0])
        self.assertEqual(fixture.query("cassie").replace("%s", "?"), fixture.query("duckdb"))
        self.assertEqual(
            fixture.expected,
            (("000", 3, 12), ("001", 4, 1015), ("002", 3, 1009), ("003", 3, 1012)),
        )

    def test_should_report_only_observed_groups_at_sparse_selectivity(self):
        # Arrange
        case = GroupReport(selectivity=1, group_count=512)

        # Act
        fixture = case.fixture(12)

        # Assert
        self.assertEqual(len(fixture.expected), 10)
        self.assertEqual(fixture.expected[0], ("000", 1, 0))
        self.assertEqual(fixture.expected[1], ("072", 1, 8))
        self.assertEqual(fixture.expected[-1], ("511", 1, 7))

    def test_should_keep_join_counts_fixed_and_return_the_exact_capped_hot_page(self):
        # Arrange
        row_count = 70

        # Act
        fixtures = [(fanout, Fanout(fanout).fixture(row_count)) for fanout in (1, 16, 64)]

        # Assert
        for fanout, fixture in fixtures:
            with self.subTest(fanout=fanout):
                owners, orders = fixture.tables
                self.assertEqual(len(list(owners.rows())), row_count)
                self.assertEqual(
                    [row[1] for row in orders.rows()],
                    [0] * fanout + list(range(1, row_count - fanout + 1)),
                )
                self.assertEqual(fixture.comparison, "duckdb")
                self.assertEqual(fixture.parameters, (0, 50))
                self.assertEqual(
                    fixture.expected,
                    tuple(
                        (str(n).zfill(6), "owner-000000", n)
                        for n in range(min(fanout, 50))
                    ),
                )
