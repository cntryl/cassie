import unittest

from tools.postgres_experiments import sales


class SalesFixtureTests(unittest.TestCase):
    def test_should_reconcile_sales_rollup_and_preserve_the_previous_month(self):
        # Arrange
        fixture = sales.build(scale=1, seed=2026)
        lookup = {query.name: query.expected for query in fixture.queries}
        fact = next(table for table in fixture.tables if table.name == "sales_line")

        # Act
        rows = lookup["regional_quarter_rollup"]
        subtotals, grand_total = rows[:-1], rows[-1]
        monthly = lookup["monthly_sales_trend"]

        # Assert
        self.assertTrue(fact.columnar)
        self.assertEqual(len(fact.rows), 12_000)
        self.assertEqual(len(subtotals), 8)
        self.assertEqual(
            grand_total,
            (None, 1, sum(row[2] for row in subtotals), sum(row[3] for row in subtotals)),
        )
        self.assertEqual(lookup["quarter_fact_scan"], ((grand_total[2], grand_total[3]),))
        self.assertEqual(len(monthly), 12)
        self.assertIsNone(monthly[0][2])
        self.assertEqual(tuple(row[2] for row in monthly[1:]), tuple(row[1] for row in monthly[:-1]))

    def test_should_scale_sales_without_changing_the_dimensions(self):
        # Arrange
        first = sales.build(scale=1, seed=9)

        # Act
        repeated = sales.build(scale=1, seed=9)
        larger = sales.build(scale=2, seed=9)

        # Assert
        self.assertEqual(first, repeated)
        self.assertEqual(first.tables[:-1], larger.tables[:-1])
        self.assertEqual(len(larger.tables[-1].rows), 2 * len(first.tables[-1].rows))
