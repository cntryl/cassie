"""Contract checks for the shared ordered-read qualification fixture."""

import unittest

from tools.ordered_read_qualification import dashboard, dashboard_case, key_case, page_case, checkpoint_case


class OrderedReadQualificationTests(unittest.TestCase):
    def test_dashboard_keeps_registered_fixture(self):
        orders, accounts, products, checkpoint = dashboard().tables
        self.assertEqual((len(orders.rows), len(accounts.rows), len(products.rows)),
                         (10_012, 16, 32))
        self.assertEqual(checkpoint.rows, ((99, 0),))
        self.assertEqual(orders.rows[12][0:3], (100000, 99, "open"))

    def test_dashboard_control_has_exact_dependent_rows(self):
        expected = dashboard_case().expected
        self.assertEqual(expected[0], (12, "target-12", "account-12", "product-22", 154))
        self.assertEqual(expected[-1][0], 3)

    def test_key_oracle_covers_match_miss_tenant_and_status(self):
        self.assertEqual(key_case(109970, 99, "open").expected,
                         ((109970, 99, "open", "noise-9970", 3, 19),))
        for key, tenant, status in [(200006, 99, "open"), (109970, 7, "open"),
                                    (109970, 99, "closed")]:
            self.assertEqual(key_case(key, tenant, status).expected, ())

    def test_cursor_excludes_its_tied_boundary_in_both_forms(self):
        first = page_case()
        disjunctive = page_case(100035)
        row_comparison = page_case(100035, row_cursor=True)
        self.assertEqual(len(first.expected), 25)
        self.assertEqual(disjunctive.expected, row_comparison.expected)
        self.assertEqual(disjunctive.expected[0][0], 100015)
        self.assertNotIn(100035, [row[0] for row in disjunctive.expected])

    def test_checkpoint_oracles_distinguish_unpublished_and_acknowledged_rows(self):
        self.assertEqual(checkpoint_case(1, old=True).expected,
                         ((0, None, None, None, None, None, None),))
        self.assertEqual(checkpoint_case(1).expected,
                         ((1, 200001, 99, "open", "event-1", 1, 1),))
