"""A single-currency accrual ledger with integer cents and a Q3 2025 close."""

from __future__ import annotations

from collections import Counter
from dataclasses import dataclass
from random import Random

from .model import Query, Table, Workload


PERIOD_START = "2025-07-01"
PERIOD_END = "2025-10-01"
LARGE_POSTING_CENTS = 10_000

ACCOUNTS = (
    (1000, "Checking", "asset", "true"),
    (1010, "Savings", "asset", "true"),
    (1100, "Accounts receivable", "asset", "false"),
    (1500, "Equipment", "asset", "false"),
    (1590, "Accumulated depreciation", "asset", "false"),
    (2100, "Sales tax payable", "liability", "false"),
    (2500, "Bank loan", "liability", "false"),
    (3000, "Owner capital", "equity", "false"),
    (3100, "Owner distributions", "equity", "false"),
    (4000, "Product revenue", "revenue", "false"),
    (4100, "Service revenue", "revenue", "false"),
    (5100, "Wages", "expense", "false"),
    (5200, "Payroll taxes", "expense", "false"),
    (5300, "Rent", "expense", "false"),
    (5500, "Interest expense", "expense", "false"),
    (5600, "Depreciation expense", "expense", "false"),
)


@dataclass(frozen=True)
class Entry:
    posted_on: str
    memo: str
    cash_activity: str | None
    # Positive amounts are debits and negative amounts are credits.
    lines: tuple[tuple[int, int], ...]


def _entries(scale: int, seed: int) -> tuple[Entry, ...]:
    rng = Random(seed)
    opening_entries = [
        Entry("2025-01-01", "Owner investment", "financing", ((1000, 2_000_000), (3000, -2_000_000))),
        Entry("2025-01-01", "Loan proceeds", "financing", ((1000, 1_000_000), (2500, -1_000_000))),
    ]
    entries = opening_entries * scale
    for month in range(1, 13):
        for batch in range(8 * scale):
            day = (batch * 3) % 25 + 1
            sale_day = f"2025-{month:02}-{day:02}"
            collection_day = f"2025-{month:02}-{day + 2:02}"
            sale = rng.randint(2_500, 85_000)
            tax = sale // 20
            invoice = rng.randint(5_000, 32_000)
            collection = invoice - rng.randint(0, 2_500)
            wages = rng.randint(9_000, 23_000)
            payroll_tax = wages // 10
            rent = rng.randint(2_000, 12_000)
            equipment = rng.randint(6_000, 42_000)
            principal = rng.randint(2_000, 8_000)
            interest = rng.randint(200, 1_100)
            transfer = rng.randint(600, 2_000)
            distribution = rng.randint(500, 2_500)
            entries.extend((
                Entry(sale_day, "Taxable cash sale", "operating", ((1000, sale + tax), (4000, -sale), (2100, -tax))),
                Entry(sale_day, "Service invoice", None, ((1100, invoice), (4100, -invoice))),
                Entry(collection_day, "Invoice collection", "operating", ((1000, collection), (1100, -collection))),
                Entry(sale_day, "Payroll", "operating", ((5100, wages), (5200, payroll_tax), (1000, -wages - payroll_tax))),
                Entry(sale_day, "Rent payment", "operating", ((5300, rent), (1000, -rent))),
                Entry(sale_day, "Equipment purchase", "investing", ((1500, equipment), (1000, -equipment))),
                Entry(sale_day, "Principal repayment", "financing", ((2500, principal), (1000, -principal))),
                Entry(sale_day, "Interest payment", "operating", ((5500, interest), (1000, -interest))),
                Entry(sale_day, "Internal cash transfer", None, ((1010, transfer), (1000, -transfer))),
                Entry(sale_day, "Owner distribution", "financing", ((3100, distribution), (1000, -distribution))),
            ))
        depreciation = rng.randint(2_000, 7_000) * scale
        entries.append(Entry(f"2025-{month:02}-28", "Depreciation", None, ((5600, depreciation), (1590, -depreciation))))

    entries.extend((
        Entry("2025-06-30", "Prior quarter sale", "operating", ((1000, 2_010), (4000, -2_010))),
        Entry(PERIOD_START, "Quarter opening sale", "operating", ((1000, 2_020), (4000, -2_020))),
        Entry("2025-09-30", "Quarter closing sale", "operating", ((1000, 2_030), (4000, -2_030))),
        Entry(PERIOD_END, "Next quarter sale", "operating", ((1000, 2_040), (4000, -2_040))),
    ))
    return tuple(sorted(entries, key=lambda entry: entry.posted_on))


def _report_queries(entries: tuple[Entry, ...]) -> tuple[Query, ...]:
    account_types = {account_id: kind for account_id, _, kind, _ in ACCOUNTS}
    cash_accounts = {account_id for account_id, _, _, is_cash in ACCOUNTS if is_cash == "true"}
    period_balances: Counter[str] = Counter()
    closing_balances: Counter[str] = Counter()
    cash_flows: Counter[str] = Counter()
    cash_opening = cash_closing = 0
    unbalanced = []
    large_count = large_debits = large_credits = 0

    for journal_id, entry in enumerate(entries, 1):
        if sum(amount for _, amount in entry.lines) != 0:
            unbalanced.append((journal_id,))
        for account_id, amount in entry.lines:
            if abs(amount) >= LARGE_POSTING_CENTS:
                large_count += 1
                large_debits += max(amount, 0)
                large_credits += max(-amount, 0)
            if entry.posted_on >= PERIOD_END:
                continue
            kind = account_types[account_id]
            closing_balances[kind] += amount
            in_period = entry.posted_on >= PERIOD_START
            if in_period:
                period_balances[kind] += amount
            if account_id in cash_accounts:
                cash_closing += amount
                if not in_period:
                    cash_opening += amount
                elif entry.cash_activity is not None:
                    cash_flows[entry.cash_activity] += amount

    revenue = -period_balances["revenue"]
    expenses = period_balances["expense"]
    assets = closing_balances["asset"]
    liabilities = -closing_balances["liability"]
    capital = -closing_balances["equity"]
    earnings = -closing_balances["revenue"] - closing_balances["expense"]
    total_equity = capital + earnings

    return (
        Query(
            "profit_and_loss",
            f"""
            SELECT COALESCE(SUM(CASE WHEN a.account_kind = 'revenue'
                       THEN p.credit_cents - p.debit_cents ELSE 0 END), 0) AS revenue_cents,
                   COALESCE(SUM(CASE WHEN a.account_kind = 'expense'
                       THEN p.debit_cents - p.credit_cents ELSE 0 END), 0) AS expense_cents,
                   COALESCE(SUM(p.credit_cents - p.debit_cents), 0) AS net_income_cents
            FROM gl_posting p
            JOIN gl_account a ON a.account_id = p.account_id
            JOIN gl_journal j ON j.journal_id = p.journal_id
            WHERE j.posted_on >= DATE '{PERIOD_START}' AND j.posted_on < DATE '{PERIOD_END}'
              AND a.account_kind IN ('revenue', 'expense')
            """,
            ((revenue, expenses, revenue - expenses),),
        ),
        Query(
            "balance_sheet",
            f"""
            SELECT COALESCE(SUM(CASE WHEN a.account_kind = 'asset'
                       THEN p.debit_cents - p.credit_cents ELSE 0 END), 0) AS assets_cents,
                   COALESCE(SUM(CASE WHEN a.account_kind = 'liability'
                       THEN p.credit_cents - p.debit_cents ELSE 0 END), 0) AS liabilities_cents,
                   COALESCE(SUM(CASE WHEN a.account_kind = 'equity'
                       THEN p.credit_cents - p.debit_cents ELSE 0 END), 0) AS capital_cents,
                   COALESCE(SUM(CASE WHEN a.account_kind IN ('revenue', 'expense')
                       THEN p.credit_cents - p.debit_cents ELSE 0 END), 0) AS earnings_cents,
                   COALESCE(SUM(CASE WHEN a.account_kind IN ('equity', 'revenue', 'expense')
                       THEN p.credit_cents - p.debit_cents ELSE 0 END), 0) AS total_equity_cents,
                   COALESCE(SUM(p.debit_cents - p.credit_cents), 0) AS balance_difference_cents
            FROM gl_posting p
            JOIN gl_account a ON a.account_id = p.account_id
            JOIN gl_journal j ON j.journal_id = p.journal_id
            WHERE j.posted_on < DATE '{PERIOD_END}'
            """,
            ((assets, liabilities, capital, earnings, total_equity, assets - liabilities - total_equity),),
        ),
        Query(
            "cash_flow",
            f"""
            SELECT COALESCE(SUM(CASE WHEN j.posted_on < DATE '{PERIOD_START}'
                       THEN p.debit_cents - p.credit_cents ELSE 0 END), 0) AS opening_cash_cents,
                   COALESCE(SUM(CASE WHEN j.posted_on >= DATE '{PERIOD_START}'
                       AND j.cash_activity = 'operating'
                       THEN p.debit_cents - p.credit_cents ELSE 0 END), 0) AS operating_cents,
                   COALESCE(SUM(CASE WHEN j.posted_on >= DATE '{PERIOD_START}'
                       AND j.cash_activity = 'investing'
                       THEN p.debit_cents - p.credit_cents ELSE 0 END), 0) AS investing_cents,
                   COALESCE(SUM(CASE WHEN j.posted_on >= DATE '{PERIOD_START}'
                       AND j.cash_activity = 'financing'
                       THEN p.debit_cents - p.credit_cents ELSE 0 END), 0) AS financing_cents,
                   COALESCE(SUM(p.debit_cents - p.credit_cents), 0) AS closing_cash_cents
            FROM gl_posting p
            JOIN gl_account a ON a.account_id = p.account_id
            JOIN gl_journal j ON j.journal_id = p.journal_id
            WHERE j.posted_on < DATE '{PERIOD_END}' AND a.is_cash
            """,
            ((cash_opening, cash_flows["operating"], cash_flows["investing"], cash_flows["financing"], cash_closing),),
        ),
        Query(
            "unbalanced_journals",
            """
            SELECT journal_id
            FROM gl_posting
            GROUP BY journal_id
            HAVING SUM(debit_cents) <> SUM(credit_cents)
            ORDER BY journal_id
            """,
            tuple(unbalanced),
        ),
        Query(
            "large_posting_totals",
            f"""
            SELECT COUNT(*) AS posting_count, SUM(debit_cents) AS debit_cents,
                   SUM(credit_cents) AS credit_cents
            FROM gl_posting
            WHERE debit_cents >= {LARGE_POSTING_CENTS} OR credit_cents >= {LARGE_POSTING_CENTS}
            """,
            ((large_count, large_debits if large_count else None, large_credits if large_count else None),),
        ),
    )


def build(scale: int, seed: int) -> Workload:
    entries = _entries(scale, seed)
    journal_rows = tuple(
        (journal_id, entry.posted_on, entry.memo, entry.cash_activity)
        for journal_id, entry in enumerate(entries, 1)
    )
    posting_rows = tuple(
        (journal_id, line_no, account_id, max(amount, 0), max(-amount, 0))
        for journal_id, entry in enumerate(entries, 1)
        for line_no, (account_id, amount) in enumerate(entry.lines, 1)
    )
    return Workload(
        "accounting",
        (
            Table(
                "gl_account",
                """
                account_id INTEGER PRIMARY KEY, name TEXT NOT NULL,
                account_kind TEXT NOT NULL, is_cash BOOLEAN NOT NULL
                """,
                ACCOUNTS,
            ),
            Table(
                "gl_journal",
                "journal_id INTEGER PRIMARY KEY, posted_on DATE NOT NULL, memo TEXT NOT NULL, cash_activity TEXT",
                journal_rows,
                ("CREATE INDEX gl_journal_posted_on_idx ON gl_journal (posted_on)",),
            ),
            Table(
                "gl_posting",
                """
                journal_id INTEGER NOT NULL REFERENCES gl_journal(journal_id),
                line_no INTEGER NOT NULL,
                account_id INTEGER NOT NULL REFERENCES gl_account(account_id),
                debit_cents INTEGER NOT NULL CHECK (debit_cents >= 0),
                credit_cents INTEGER NOT NULL CHECK (credit_cents >= 0),
                PRIMARY KEY (journal_id, line_no)
                """,
                posting_rows,
                ("CREATE INDEX gl_posting_account_idx ON gl_posting (account_id)",),
                columnar=True,
            ),
        ),
        _report_queries(entries),
    )
