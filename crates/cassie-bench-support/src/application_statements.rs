//! The 14 statements of the PostgreSQL read-model comparison (seed 42 application fixture),
//! verbatim, with the table definitions they read, so subsystem cases measure the SQL the
//! comparison scores.

/// Table and index definitions of the three application workloads (14 tables, 6 indexes).
pub const SCHEMA: [&str; 20] = [
    "CREATE TABLE sales_calendar (day_id INTEGER PRIMARY KEY, sale_date DATE NOT NULL, month_id INTEGER NOT NULL)",
    "CREATE TABLE sales_regions (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
    "CREATE TABLE sales_products (id INTEGER PRIMARY KEY, sku TEXT NOT NULL, category TEXT NOT NULL, list_cents INTEGER NOT NULL)",
    "CREATE TABLE sales_line (id INTEGER PRIMARY KEY, day_id INTEGER NOT NULL REFERENCES sales_calendar(day_id), region_id INTEGER NOT NULL REFERENCES sales_regions(id), product_id INTEGER NOT NULL REFERENCES sales_products(id), units INTEGER NOT NULL, gross_cents INTEGER NOT NULL, discount_cents INTEGER NOT NULL, net_cents INTEGER NOT NULL, channel TEXT NOT NULL)",
    "CREATE INDEX sales_line_region_day_idx ON sales_line (region_id, day_id)",
    "CREATE TABLE rbac_users (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
    "CREATE TABLE rbac_groups (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
    "CREATE TABLE rbac_roles (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
    "CREATE TABLE rbac_permissions (id INTEGER PRIMARY KEY, code TEXT NOT NULL)",
    "CREATE TABLE rbac_memberships (user_id INTEGER NOT NULL REFERENCES rbac_users(id), group_id INTEGER NOT NULL REFERENCES rbac_groups(id), PRIMARY KEY (user_id, group_id))",
    "CREATE TABLE rbac_group_roles (group_id INTEGER NOT NULL REFERENCES rbac_groups(id), role_id INTEGER NOT NULL REFERENCES rbac_roles(id), PRIMARY KEY (group_id, role_id))",
    "CREATE TABLE rbac_role_permissions (role_id INTEGER NOT NULL REFERENCES rbac_roles(id), permission_id INTEGER NOT NULL REFERENCES rbac_permissions(id), PRIMARY KEY (role_id, permission_id))",
    "CREATE INDEX rbac_memberships_group_idx ON rbac_memberships (group_id)",
    "CREATE TABLE gl_account (account_id INTEGER PRIMARY KEY, name TEXT NOT NULL, account_kind TEXT NOT NULL, is_cash BOOLEAN NOT NULL)",
    "CREATE TABLE gl_journal (journal_id INTEGER PRIMARY KEY, posted_on DATE NOT NULL, memo TEXT NOT NULL, cash_activity TEXT)",
    "CREATE TABLE gl_posting (journal_id INTEGER NOT NULL REFERENCES gl_journal(journal_id), line_no INTEGER NOT NULL, account_id INTEGER NOT NULL REFERENCES gl_account(account_id), debit_cents INTEGER NOT NULL CHECK (debit_cents >= 0), credit_cents INTEGER NOT NULL CHECK (credit_cents >= 0), PRIMARY KEY (journal_id, line_no))",
    "CREATE INDEX gl_posting_account_idx ON gl_posting (account_id)",
    "CREATE INDEX rbac_group_roles_role_idx ON rbac_group_roles (role_id)",
    "CREATE INDEX rbac_role_permissions_permission_idx ON rbac_role_permissions (permission_id)",
    "CREATE INDEX gl_journal_posted_on_idx ON gl_journal (posted_on)",
];

pub const STATEMENTS: [(&str, &str); 14] = [
    (
        "regional_quarter_rollup",
        r"
                SELECT r.name, GROUPING(r.name) AS is_total, SUM(s.net_cents), COUNT(*)
                FROM sales_line AS s
                JOIN sales_calendar AS d ON d.day_id = s.day_id
                JOIN sales_regions AS r ON r.id = s.region_id
                WHERE d.month_id BETWEEN 202504 AND 202506
                GROUP BY ROLLUP(r.name)
                ORDER BY 2, 1 NULLS LAST
                ",
    ),
    (
        "monthly_sales_trend",
        r"
                WITH monthly AS (
                    SELECT d.month_id, SUM(s.net_cents) AS net_cents
                    FROM sales_line AS s
                    JOIN sales_calendar AS d ON d.day_id = s.day_id
                    WHERE s.region_id = 1
                    GROUP BY d.month_id
                )
                SELECT month_id, net_cents, LAG(net_cents) OVER (ORDER BY month_id)
                FROM monthly
                ORDER BY month_id
                ",
    ),
    (
        "regional_category_sales",
        r"
                SELECT p.category, SUM(s.net_cents), SUM(s.units)
                FROM sales_line AS s
                JOIN sales_products AS p ON p.id = s.product_id
                WHERE s.region_id = 1
                    AND s.day_id BETWEEN 20250401 AND 20250630
                GROUP BY p.category
                ORDER BY p.category
                ",
    ),
    (
        "quarter_fact_scan",
        r"
                SELECT SUM(net_cents), COUNT(*)
                FROM sales_line
                WHERE day_id BETWEEN 20250401 AND 20250630
                ",
    ),
    (
        "effective_permissions",
        r"
            SELECT DISTINCT p.id, p.code
            FROM rbac_users AS u
            JOIN rbac_memberships AS m ON m.user_id = u.id
            JOIN rbac_group_roles AS a ON a.group_id = m.group_id
            JOIN rbac_role_permissions AS rp ON rp.role_id = a.role_id
            JOIN rbac_permissions AS p ON p.id = rp.permission_id
            WHERE u.id = 1
            ORDER BY p.id, p.code
        ",
    ),
    (
        "permission_granted",
        r"
            SELECT DISTINCT p.id, p.code
            FROM rbac_users AS u
            JOIN rbac_memberships AS m ON m.user_id = u.id
            JOIN rbac_group_roles AS a ON a.group_id = m.group_id
            JOIN rbac_role_permissions AS rp ON rp.role_id = a.role_id
            JOIN rbac_permissions AS p ON p.id = rp.permission_id
            WHERE u.id = 1 AND p.id = 1
            ORDER BY p.id, p.code
        ",
    ),
    (
        "permission_ungranted",
        r"
            SELECT DISTINCT p.id, p.code
            FROM rbac_users AS u
            JOIN rbac_memberships AS m ON m.user_id = u.id
            JOIN rbac_group_roles AS a ON a.group_id = m.group_id
            JOIN rbac_role_permissions AS rp ON rp.role_id = a.role_id
            JOIN rbac_permissions AS p ON p.id = rp.permission_id
            WHERE u.id = 1 AND p.id = 384
            ORDER BY p.id, p.code
        ",
    ),
    (
        "user_without_membership",
        r"
            SELECT DISTINCT p.id, p.code
            FROM rbac_users AS u
            JOIN rbac_memberships AS m ON m.user_id = u.id
            JOIN rbac_group_roles AS a ON a.group_id = m.group_id
            JOIN rbac_role_permissions AS rp ON rp.role_id = a.role_id
            JOIN rbac_permissions AS p ON p.id = rp.permission_id
            WHERE u.id = 1500
            ORDER BY p.id, p.code
        ",
    ),
    (
        "users_with_permission",
        r"
            SELECT DISTINCT u.id, u.name
            FROM rbac_permissions AS p
            JOIN rbac_role_permissions AS rp ON rp.permission_id = p.id
            JOIN rbac_group_roles AS a ON a.role_id = rp.role_id
            JOIN rbac_memberships AS m ON m.group_id = a.group_id
            JOIN rbac_users AS u ON u.id = m.user_id
            WHERE p.id = 1
            ORDER BY u.id, u.name
        ",
    ),
    (
        "profit_and_loss",
        r"
            SELECT COALESCE(SUM(CASE WHEN a.account_kind = 'revenue'
                       THEN p.credit_cents - p.debit_cents ELSE 0 END), 0) AS revenue_cents,
                   COALESCE(SUM(CASE WHEN a.account_kind = 'expense'
                       THEN p.debit_cents - p.credit_cents ELSE 0 END), 0) AS expense_cents,
                   COALESCE(SUM(p.credit_cents - p.debit_cents), 0) AS net_income_cents
            FROM gl_posting p
            JOIN gl_account a ON a.account_id = p.account_id
            JOIN gl_journal j ON j.journal_id = p.journal_id
            WHERE j.posted_on >= DATE '2025-07-01' AND j.posted_on < DATE '2025-10-01'
              AND a.account_kind IN ('revenue', 'expense')
            ",
    ),
    (
        "balance_sheet",
        r"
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
            WHERE j.posted_on < DATE '2025-10-01'
            ",
    ),
    (
        "cash_flow",
        r"
            SELECT COALESCE(SUM(CASE WHEN j.posted_on < DATE '2025-07-01'
                       THEN p.debit_cents - p.credit_cents ELSE 0 END), 0) AS opening_cash_cents,
                   COALESCE(SUM(CASE WHEN j.posted_on >= DATE '2025-07-01'
                       AND j.cash_activity = 'operating'
                       THEN p.debit_cents - p.credit_cents ELSE 0 END), 0) AS operating_cents,
                   COALESCE(SUM(CASE WHEN j.posted_on >= DATE '2025-07-01'
                       AND j.cash_activity = 'investing'
                       THEN p.debit_cents - p.credit_cents ELSE 0 END), 0) AS investing_cents,
                   COALESCE(SUM(CASE WHEN j.posted_on >= DATE '2025-07-01'
                       AND j.cash_activity = 'financing'
                       THEN p.debit_cents - p.credit_cents ELSE 0 END), 0) AS financing_cents,
                   COALESCE(SUM(p.debit_cents - p.credit_cents), 0) AS closing_cash_cents
            FROM gl_posting p
            JOIN gl_account a ON a.account_id = p.account_id
            JOIN gl_journal j ON j.journal_id = p.journal_id
            WHERE j.posted_on < DATE '2025-10-01' AND a.is_cash
            ",
    ),
    (
        "unbalanced_journals",
        r"
            SELECT journal_id
            FROM gl_posting
            GROUP BY journal_id
            HAVING SUM(debit_cents) <> SUM(credit_cents)
            ORDER BY journal_id
            ",
    ),
    (
        "large_posting_totals",
        r"
            SELECT COUNT(*) AS posting_count, SUM(debit_cents) AS debit_cents,
                   SUM(credit_cents) AS credit_cents
            FROM gl_posting
            WHERE debit_cents >= 10000 OR credit_cents >= 10000
            ",
    ),
];
