import unittest
from collections import Counter

from tools.postgres_experiments.accounting import Entry, _report_queries, build


class AccountingTests(unittest.TestCase):
    def test_should_reconcile_accrual_statements_and_direct_cash_flow(self):
        # Arrange
        entries = (
            Entry("2025-06-30", "Capital", "financing", ((1000, 10_000), (3000, -10_000))),
            Entry("2025-07-01", "Invoice", None, ((1100, 2_500), (4000, -2_500))),
            Entry("2025-07-02", "Collection", "operating", ((1000, 1_000), (1100, -1_000))),
            Entry("2025-07-03", "Equipment", "investing", ((1500, 500), (1000, -500))),
            Entry("2025-07-04", "Loan proceeds", "financing", ((1000, 3_000), (2500, -3_000))),
            Entry("2025-07-05", "Depreciation", None, ((5600, 50), (1590, -50))),
            Entry("2025-07-06", "Payroll", "operating", ((5100, 400), (1000, -400))),
            Entry("2025-07-07", "Cash transfer", None, ((1010, 1_000), (1000, -1_000))),
            Entry("2025-09-30", "Cash sale", "operating", ((1000, 200), (4000, -200))),
            Entry("2025-10-01", "Next quarter", "operating", ((1000, 700), (4000, -700))),
        )

        # Act
        answers = {query.name: query.expected for query in _report_queries(entries)}

        # Assert
        self.assertEqual(answers["profit_and_loss"], ((2_700, 450, 2_250),))
        self.assertEqual(answers["balance_sheet"], ((15_250, 3_000, 10_000, 2_250, 12_250, 0),))
        self.assertEqual(answers["cash_flow"], ((10_000, 800, -500, 3_000, 13_300),))
        self.assertEqual(answers["large_posting_totals"], ((2, 10_000, 10_000),))

    def test_should_balance_every_journal_and_keep_amounts_on_one_side(self):
        # Arrange
        workload = build(scale=1, seed=19)
        accounts, journal, postings = (table.rows for table in workload.tables)
        account_ids = {row[0] for row in accounts}

        # Act
        net_by_journal = Counter()
        for journal_id, _, account_id, debit, credit in postings:
            net_by_journal[journal_id] += debit - credit
            self.assertIn(account_id, account_ids)
            self.assertTrue((debit > 0 and credit == 0) or (credit > 0 and debit == 0))

        # Assert
        self.assertEqual(net_by_journal.keys(), {row[0] for row in journal})
        self.assertTrue(all(balance == 0 for balance in net_by_journal.values()))
        self.assertGreater(len(postings), 2_000)
        self.assertTrue(any(posting[1] == 3 for posting in postings))

    def test_should_label_cash_accounts_with_boolean_input(self):
        # Arrange
        accounts = build(scale=1, seed=19).tables[0]

        # Act
        cash_flags = {row[0]: row[3] for row in accounts.rows}

        # Assert
        self.assertEqual({code for code, flag in cash_flags.items() if flag == "true"}, {1000, 1010})
        self.assertEqual(set(cash_flags.values()), {"true", "false"})

    def test_should_scale_transaction_volume_and_reproduce_seeded_rows(self):
        # Arrange
        workload = build(scale=1, seed=19)

        # Act
        repeated = build(scale=1, seed=19)
        other_seed = build(scale=1, seed=20)
        larger = build(scale=2, seed=19)
        larger_answers = {query.name: query.expected for query in larger.queries}
        opening, operating, investing, financing, closing = larger_answers["cash_flow"][0]

        # Assert
        self.assertEqual(workload, repeated)
        self.assertNotEqual(workload.tables[2].rows, other_seed.tables[2].rows)
        self.assertEqual(workload.tables[0].rows, larger.tables[0].rows)
        self.assertGreater(len(larger.tables[2].rows), len(workload.tables[2].rows))
        self.assertEqual(sum(row[2] == "Owner investment" for row in larger.tables[1].rows), 2)
        self.assertEqual(sum(row[2] == "Loan proceeds" for row in larger.tables[1].rows), 2)
        self.assertEqual(opening + operating + investing + financing, closing)
