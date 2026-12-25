//! COMMIT after another session took a key that this transaction's upsert had
//! proposed. No waiting is involved: a composite key with a DATE column, and a
//! plain unique index, are not claimed before the insert. The other session
//! therefore commits between two statements of this one.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::app::CassieSession;
use cassie::types::Value;

const ORDERS: &str = "CREATE TABLE orders (id INT PRIMARY KEY, status TEXT)";
const DAILY: &str = "CREATE TABLE daily (tenant INT, day DATE, n INT, PRIMARY KEY (tenant, day))";
const NEW_ORDER: &str = "INSERT INTO orders VALUES (1, 'new') \
     ON CONFLICT (id) DO UPDATE SET status = excluded.status";
const SHIP: &str = "UPDATE orders SET status = 'shipped' WHERE id = 1";
const COUNT: &str = "INSERT INTO daily VALUES (7, '2026-12-23', 1) \
     ON CONFLICT (tenant, day) DO UPDATE SET n = daily.n + excluded.n";
const COUNTERS: &str = "SELECT tenant, day::text, n FROM daily ORDER BY tenant, day";

struct Race {
    fixture: SqlFixture,
    other: CassieSession,
}

impl Race {
    fn new(tables: &[&str]) -> Self {
        let fixture = sql_fixture("upsert-commit-retry", tables);
        let other = fixture.cassie.create_session("other", None);
        Self { fixture, other }
    }

    /// Runs `sql` in the transaction's session.
    fn own(&self, sql: &str) {
        self.fixture.execute(sql).expect(sql);
    }

    /// Runs `sql` in the other session, where it commits at once.
    fn elsewhere(&self, sql: &str) {
        self.fixture
            .cassie
            .execute_sql(&self.other, sql, vec![])
            .expect(sql);
    }

    /// Stages `own` in a transaction, then commits `elsewhere` beside it.
    /// Returns the SQLSTATE when COMMIT fails.
    fn commit(&self, own: &[&str], elsewhere: &[&str]) -> Result<(), String> {
        self.own("BEGIN");
        for sql in own {
            self.own(sql);
        }
        for sql in elsewhere {
            self.elsewhere(sql);
        }
        self.finish()
    }

    fn finish(&self) -> Result<(), String> {
        self.fixture
            .execute("COMMIT")
            .map(|_| ())
            .map_err(|error| error.sql_state().to_owned())
    }

    fn rows(&self, sql: &str) -> Vec<Vec<Value>> {
        self.fixture.rows(sql)
    }
}

fn counter(tenant: i64, day: &str, n: i64) -> Vec<Value> {
    vec![
        Value::Int64(tenant),
        Value::String(day.to_owned()),
        Value::Int64(n),
    ]
}

/// An upsert that only replaces a smaller number.
fn raise(n: i64) -> String {
    format!(
        "INSERT INTO daily VALUES (7, '2026-12-23', {n}) ON CONFLICT (tenant, day) \
         DO UPDATE SET n = excluded.n WHERE daily.n < excluded.n"
    )
}

fn refused(sql_state: &str) -> Result<(), String> {
    Err(sql_state.to_owned())
}

#[test]
fn should_resolve_an_expression_index_collision_at_commit() {
    // Arrange
    let race = Race::new(&[
        "CREATE TABLE items (code TEXT, n INT)",
        "CREATE UNIQUE INDEX items_code ON items (lower(code))",
    ]);

    // Act
    let committed = race.commit(
        &["INSERT INTO items VALUES ('lower', 1) \
           ON CONFLICT (lower(code)) DO UPDATE SET n = items.n + excluded.n"],
        &["INSERT INTO items VALUES ('LOWER', 10)"],
    );

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(
        race.rows("SELECT code, n FROM items"),
        [[Value::String("LOWER".to_owned()), Value::Int64(11)]]
    );
}

#[test]
fn should_keep_a_later_update_when_another_table_conflicts_at_commit() {
    // Arrange
    let race = Race::new(&[ORDERS, DAILY]);

    // Act
    let committed = race.commit(&[NEW_ORDER, SHIP, COUNT], &[COUNT]);

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(
        race.rows("SELECT id, status FROM orders"),
        [vec![Value::Int64(1), Value::String("shipped".to_owned())]]
    );
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 2)]);
}

#[test]
fn should_keep_a_later_delete_when_another_table_conflicts_at_commit() {
    // Arrange
    let race = Race::new(&[ORDERS, DAILY]);

    // Act
    let committed = race.commit(
        &[NEW_ORDER, "DELETE FROM orders WHERE id = 1", COUNT],
        &[COUNT],
    );

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(race.rows("SELECT id FROM orders"), [] as [Vec<Value>; 0]);
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 2)]);
}

#[test]
fn should_keep_a_later_update_of_a_row_beside_the_conflicting_one() {
    // Arrange
    let race = Race::new(&[DAILY]);

    // Act
    let committed = race.commit(
        &[
            "INSERT INTO daily VALUES (7, '2026-12-23', 1), (8, '2026-12-23', 1) \
             ON CONFLICT (tenant, day) DO UPDATE SET n = daily.n + excluded.n",
            "UPDATE daily SET n = 50 WHERE tenant = 8",
        ],
        &[COUNT],
    );

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(
        race.rows(COUNTERS),
        [counter(7, "2026-12-23", 2), counter(8, "2026-12-23", 50)]
    );
}

#[test]
fn should_keep_a_later_delete_of_a_row_beside_the_conflicting_one() {
    // Arrange
    let race = Race::new(&[DAILY]);
    let both = "INSERT INTO daily VALUES (7, '2026-12-23', 1), (8, '2026-12-23', 1) \
                ON CONFLICT (tenant, day) DO UPDATE SET n = daily.n + excluded.n";

    // Act
    let committed = race.commit(&[both, "DELETE FROM daily WHERE tenant = 8"], &[COUNT]);

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 2)]);
}

#[test]
fn should_keep_both_upserts_of_a_row_that_does_not_conflict() {
    // Arrange
    let race = Race::new(&[DAILY]);
    let beside = "INSERT INTO daily VALUES (8, '2026-12-23', 1) \
         ON CONFLICT (tenant, day) DO UPDATE SET n = daily.n + excluded.n";

    // Act
    let committed = race.commit(&[beside, beside, COUNT], &[COUNT]);

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(
        race.rows(COUNTERS),
        [counter(7, "2026-12-23", 2), counter(8, "2026-12-23", 2)]
    );
}

#[test]
fn should_resolve_each_conflicting_row_once_against_the_committed_one() {
    // Arrange
    let weekly = "CREATE TABLE weekly (tenant INT, day DATE, n INT, PRIMARY KEY (tenant, day))";
    let race = Race::new(&[DAILY, weekly]);
    let count_weekly = "INSERT INTO weekly VALUES (7, '2026-12-21', 10) \
         ON CONFLICT (tenant, day) DO UPDATE SET n = weekly.n + excluded.n";
    let count_two_days = "INSERT INTO daily VALUES (7, '2026-12-22', 1), (7, '2026-12-23', 1) \
         ON CONFLICT (tenant, day) DO UPDATE SET n = daily.n + excluded.n";

    // Act
    let committed = race.commit(
        &[count_two_days, count_weekly],
        &[count_weekly, COUNT, count_two_days],
    );

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(
        race.rows(COUNTERS),
        [counter(7, "2026-12-22", 2), counter(7, "2026-12-23", 3)]
    );
    assert_eq!(
        race.rows("SELECT tenant, day::text, n FROM weekly"),
        [counter(7, "2026-12-21", 20)]
    );
}

#[test]
fn should_count_every_upsert_of_one_new_row_after_a_conflict() {
    // Arrange
    let race = Race::new(&[DAILY]);
    let returning = format!("{COUNT} RETURNING n");

    // Act
    race.own("BEGIN");
    let first = race.rows(&returning);
    let second = race.rows(&returning);
    race.elsewhere(COUNT);
    let committed = race.finish();

    // Assert
    assert_eq!(first, [vec![Value::Int64(1)]]);
    assert_eq!(second, [vec![Value::Int64(2)]]);
    assert_eq!(committed, Ok(()));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 3)]);
}

#[test]
fn should_refuse_a_second_upsert_after_the_other_session_took_the_proposed_key() {
    // Arrange
    let race = Race::new(&[DAILY]);
    race.own("BEGIN");
    race.own(COUNT);
    race.elsewhere(COUNT);

    // Act
    let refused = race.fixture.error(COUNT);

    // Assert
    assert_eq!(refused.sql_state(), "40001");
    assert_eq!(race.finish(), Ok(()), "COMMIT ends the failed block");
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 1)]);
}

#[test]
fn should_keep_the_highest_number_when_a_guarded_upsert_meets_the_committed_row() {
    // Arrange
    let race = Race::new(&[DAILY]);
    race.own("BEGIN");
    race.own(&raise(3));
    race.elsewhere(&raise(5));

    // Act
    let returned = race.rows(&format!("{} RETURNING n", raise(4)));
    let committed = race.finish();

    // Assert
    assert_eq!(returned, [] as [Vec<Value>; 0]);
    assert_eq!(committed, Ok(()));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 5)]);
}

#[test]
fn should_check_a_filter_again_that_was_false_for_the_committed_row() {
    // Arrange
    let race = Race::new(&[DAILY]);
    race.own("BEGIN");
    race.own(
        "INSERT INTO daily VALUES (7, '2026-12-23', 3) \
         ON CONFLICT (tenant, day) DO UPDATE SET n = excluded.n",
    );
    race.elsewhere("INSERT INTO daily VALUES (7, '2026-12-23', 5)");

    // Act
    let returned = race.rows(&format!("{} RETURNING n", raise(4)));
    let committed = race.finish();

    // Assert
    assert_eq!(returned, [] as [Vec<Value>; 0]);
    assert_eq!(committed, Ok(()));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 4)]);
}

#[test]
fn should_refuse_an_upsert_that_moves_the_committed_row_away_from_the_proposed_key() {
    for action in [
        "day = '2026-12-24'",
        "(day, n) = (SELECT DATE '2026-12-24', 9)",
    ] {
        // Arrange
        let race = Race::new(&[DAILY]);
        race.own("BEGIN");
        race.own(COUNT);
        race.elsewhere("INSERT INTO daily VALUES (7, '2026-12-23', 5)");

        // Act
        let refused = race.fixture.error(&format!(
            "INSERT INTO daily VALUES (7, '2026-12-23', 1) \
             ON CONFLICT (tenant, day) DO UPDATE SET {action}"
        ));

        // Assert
        assert_eq!(refused.sql_state(), "40001", "{action}");
        assert_eq!(race.finish(), Ok(()), "COMMIT ends the failed block");
        assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 5)]);
    }
}

#[test]
fn should_move_a_committed_row_whose_key_the_transaction_did_not_propose() {
    // Arrange
    let race = Race::new(&[DAILY]);
    race.own("BEGIN");
    race.own(
        "INSERT INTO daily VALUES (8, '2026-12-23', 1) \
         ON CONFLICT (tenant, day) DO UPDATE SET n = daily.n + excluded.n",
    );
    race.elsewhere("INSERT INTO daily VALUES (7, '2026-12-23', 5)");

    // Act
    race.own(
        "INSERT INTO daily VALUES (7, '2026-12-23', 1) \
         ON CONFLICT (tenant, day) DO UPDATE SET day = '2026-12-24'",
    );
    let committed = race.finish();

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(
        race.rows(COUNTERS),
        [counter(7, "2026-12-24", 5), counter(8, "2026-12-23", 1)]
    );
}

#[test]
fn should_refuse_commit_when_the_conflicting_row_was_updated_later() {
    // Arrange
    let race = Race::new(&[ORDERS, DAILY]);

    // Act
    let committed = race.commit(
        &[
            NEW_ORDER,
            COUNT,
            "UPDATE daily SET n = n + 10 WHERE tenant = 7",
        ],
        &[COUNT],
    );

    // Assert
    assert_eq!(committed, refused("40001"));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 1)]);
    assert_eq!(race.rows("SELECT id FROM orders"), [] as [Vec<Value>; 0]);
}

#[test]
fn should_refuse_commit_when_the_conflicting_row_was_updated_between_two_upserts() {
    // Arrange
    let race = Race::new(&[DAILY]);

    // Act
    let committed = race.commit(
        &[COUNT, "UPDATE daily SET n = n * 10 WHERE tenant = 7", COUNT],
        &[COUNT],
    );

    // Assert
    assert_eq!(committed, refused("40001"));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 1)]);
}

#[test]
fn should_keep_the_other_sessions_row_when_the_proposed_row_was_deleted() {
    // Arrange
    let race = Race::new(&[DAILY]);

    // Act
    let committed = race.commit(&[COUNT, "DELETE FROM daily WHERE tenant = 7"], &[COUNT]);

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 1)]);
}

#[test]
fn should_refuse_commit_when_the_conflicting_key_was_deleted_and_proposed_again() {
    // Arrange
    let race = Race::new(&[DAILY]);

    // Act
    let committed = race.commit(
        &[COUNT, "DELETE FROM daily WHERE tenant = 7", COUNT],
        &[COUNT],
    );

    // Assert
    assert_eq!(committed, refused("40001"));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 1)]);
}

#[test]
fn should_refuse_commit_when_only_some_of_the_raced_rows_can_follow_the_other_session() {
    // Arrange
    let race = Race::new(&[DAILY]);
    let other_day = "INSERT INTO daily VALUES (7, '2026-12-24', 1) \
         ON CONFLICT (tenant, day) DO UPDATE SET n = daily.n + excluded.n";

    // Act
    let committed = race.commit(
        &[
            COUNT,
            "DELETE FROM daily WHERE day = '2026-12-23'",
            other_day,
        ],
        &[COUNT, other_day],
    );

    // Assert
    assert_eq!(committed, refused("40001"));
    assert_eq!(
        race.rows(COUNTERS),
        [counter(7, "2026-12-23", 1), counter(7, "2026-12-24", 1)]
    );
}

#[test]
fn should_keep_a_row_that_moved_away_from_the_raced_key() {
    // Arrange
    let race = Race::new(&[DAILY]);

    // Act
    let committed = race.commit(
        &[COUNT, "UPDATE daily SET day = '2026-12-24', n = 5"],
        &[COUNT],
    );

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(
        race.rows(COUNTERS),
        [counter(7, "2026-12-23", 1), counter(7, "2026-12-24", 5)]
    );
}

#[test]
fn should_report_a_duplicate_when_a_later_update_moved_the_row_to_a_taken_key() {
    // Arrange
    let race = Race::new(&[DAILY]);

    // Act
    let committed = race.commit(
        &[COUNT, "UPDATE daily SET day = '2026-12-24', n = 5"],
        &["INSERT INTO daily VALUES (7, '2026-12-24', 1)"],
    );

    // Assert
    assert_eq!(committed, refused("23505"));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-24", 1)]);
}

#[test]
fn should_discard_only_the_conflicting_do_nothing_row() {
    // Arrange
    let race = Race::new(&[DAILY]);

    // Act
    let committed = race.commit(
        &[
            "INSERT INTO daily VALUES (7, '2026-12-23', 70), (8, '2026-12-23', 80) \
             ON CONFLICT (tenant, day) DO NOTHING",
            "INSERT INTO daily VALUES (9, '2026-12-23', 90)",
        ],
        &[COUNT],
    );

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(
        race.rows(COUNTERS),
        [
            counter(7, "2026-12-23", 1),
            counter(8, "2026-12-23", 80),
            counter(9, "2026-12-23", 90)
        ]
    );
}

#[test]
fn should_apply_an_update_action_after_a_do_nothing_proposal_of_the_same_row() {
    // Arrange
    let race = Race::new(&[DAILY]);

    // Act
    let committed = race.commit(
        &[
            "INSERT INTO daily VALUES (7, '2026-12-23', 5) ON CONFLICT (tenant, day) DO NOTHING",
            COUNT,
        ],
        &[COUNT],
    );

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 2)]);
}

#[test]
fn should_check_the_action_filter_against_the_committed_row() {
    // Arrange
    let race = Race::new(&[DAILY]);

    // Act
    let committed = race.commit(&[&raise(1)], &[&raise(5)]);

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 5)]);
}

#[test]
fn should_check_a_filter_again_that_was_false_for_the_proposed_row() {
    // Arrange
    let race = Race::new(&[DAILY]);

    // Act
    let committed = race.commit(
        &[
            "INSERT INTO daily VALUES (7, '2026-12-23', 5) ON CONFLICT (tenant, day) DO NOTHING",
            "INSERT INTO daily VALUES (7, '2026-12-23', 3) ON CONFLICT (tenant, day) \
             DO UPDATE SET n = excluded.n WHERE daily.n < excluded.n",
        ],
        &[COUNT],
    );

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 3)]);
}

#[test]
fn should_forget_what_a_savepoint_rollback_undid_before_the_conflict() {
    // Arrange
    let undone = [
        "INSERT INTO daily VALUES (7, '2026-12-23', 10) \
         ON CONFLICT (tenant, day) DO UPDATE SET n = daily.n + excluded.n",
        "UPDATE daily SET n = 100 WHERE tenant = 7",
        "DELETE FROM daily WHERE tenant = 7",
    ];

    for statement in undone {
        let race = Race::new(&[DAILY]);

        // Act
        let committed = race.commit(
            &[COUNT, "SAVEPOINT s", statement, "ROLLBACK TO SAVEPOINT s"],
            &[COUNT],
        );

        // Assert
        assert_eq!(committed, Ok(()), "{statement}");
        assert_eq!(
            race.rows(COUNTERS),
            [counter(7, "2026-12-23", 2)],
            "{statement}"
        );
    }
}

#[test]
fn should_count_an_upsert_from_a_released_savepoint_after_a_conflict() {
    // Arrange
    let race = Race::new(&[DAILY]);

    // Act
    let committed = race.commit(
        &[COUNT, "SAVEPOINT s", COUNT, "RELEASE SAVEPOINT s"],
        &[COUNT],
    );

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 3)]);
}

#[test]
fn should_report_a_duplicate_when_the_retried_action_takes_another_key() {
    // Arrange
    let race = Race::new(&[
        "CREATE TABLE slots (tenant INT, day DATE, code INT, PRIMARY KEY (tenant, day))",
        "CREATE UNIQUE INDEX slots_code ON slots (code)",
    ]);

    // Act
    let committed = race.commit(
        &["INSERT INTO slots VALUES (7, '2026-12-23', 1) \
           ON CONFLICT (tenant, day) DO UPDATE SET code = 9"],
        &["INSERT INTO slots VALUES (7, '2026-12-23', 2), (8, '2026-12-23', 9)"],
    );

    // Assert
    assert_eq!(committed, refused("23505"));
    assert_eq!(
        race.rows("SELECT tenant, code FROM slots ORDER BY tenant"),
        [
            vec![Value::Int64(7), Value::Int64(2)],
            vec![Value::Int64(8), Value::Int64(9)]
        ]
    );
}

#[test]
fn should_report_a_duplicate_of_a_key_that_the_conflict_clause_does_not_name() {
    // Arrange
    let race = Race::new(&[
        "CREATE TABLE slots (tenant INT, day DATE, code INT, PRIMARY KEY (tenant, day))",
        "CREATE UNIQUE INDEX slots_code ON slots (code)",
    ]);

    // Act
    let committed = race.commit(
        &["INSERT INTO slots VALUES (7, '2026-12-23', 1) ON CONFLICT (tenant, day) DO NOTHING"],
        &["INSERT INTO slots VALUES (9, '2026-12-23', 1)"],
    );

    // Assert
    assert_eq!(committed, refused("23505"));
    assert_eq!(
        race.rows("SELECT tenant FROM slots"),
        [vec![Value::Int64(9)]]
    );
}

#[test]
fn should_refuse_commit_when_another_open_transaction_owns_the_committed_row() {
    // Arrange
    let race = Race::new(&[DAILY]);
    race.own("BEGIN");
    race.own(COUNT);
    race.elsewhere(COUNT);
    race.elsewhere("BEGIN");
    race.elsewhere("UPDATE daily SET n = n + 100 WHERE tenant = 7");

    // Act
    let committed = race.finish();
    race.elsewhere("COMMIT");

    // Assert
    assert_eq!(committed, refused("40001"));
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 101)]);
}

const PAIRS: &str =
    "CREATE TABLE pairs (tenant INT, day DATE, a INT, b INT, PRIMARY KEY (tenant, day))";
const RATES: [&str; 2] = [
    "CREATE TABLE rates (a INT, b INT)",
    "INSERT INTO rates VALUES (100, 200)",
];
const PAIR_FROM_ITSELF: &str = "INSERT INTO pairs VALUES (7, '2026-12-23', 1, 2) \
     ON CONFLICT (tenant, day) DO UPDATE SET (a, b) = (SELECT p.a + 1, p.b + 1 FROM pairs p)";
const PAIR_FROM_RATES: &str = "INSERT INTO pairs VALUES (7, '2026-12-23', 1, 2) \
     ON CONFLICT (tenant, day) DO UPDATE SET a = (SELECT r.a FROM rates r)";

#[test]
fn should_repeat_an_action_with_a_subquery_against_the_committed_row() {
    for (upsert, a, b) in [(PAIR_FROM_ITSELF, 11, 21), (PAIR_FROM_RATES, 100, 20)] {
        // Arrange
        let race = Race::new(&[PAIRS, RATES[0], RATES[1]]);

        // Act
        let committed = race.commit(
            &[upsert],
            &["INSERT INTO pairs VALUES (7, '2026-12-23', 10, 20)"],
        );

        // Assert
        assert_eq!(committed, Ok(()), "{upsert}");
        assert_eq!(
            race.rows("SELECT a, b FROM pairs"),
            [vec![Value::Int64(a), Value::Int64(b)]],
            "{upsert}"
        );
    }
}

#[test]
fn should_refuse_commit_when_the_columns_of_an_action_subquery_were_swapped_later() {
    for (upsert, table) in [(PAIR_FROM_ITSELF, "pairs"), (PAIR_FROM_RATES, "rates")] {
        // Arrange
        let race = Race::new(&[PAIRS, RATES[0], RATES[1]]);
        race.own("BEGIN");
        race.own(upsert);
        race.elsewhere("INSERT INTO pairs VALUES (7, '2026-12-23', 10, 20)");
        for (from, to) in [("a", "c"), ("b", "a"), ("c", "b")] {
            race.own(&format!("ALTER TABLE {table} RENAME COLUMN {from} TO {to}"));
        }

        // Act
        let committed = race.finish();

        // Assert
        assert_eq!(committed, refused("40001"), "{upsert}");
        assert_eq!(
            race.rows("SELECT a, b FROM pairs"),
            [vec![Value::Int64(10), Value::Int64(20)]],
            "{upsert}"
        );
        assert_eq!(
            race.rows("SELECT a, b FROM rates"),
            [vec![Value::Int64(100), Value::Int64(200)]],
            "{upsert}"
        );
    }
}

const CUSTOMERS: &str = "CREATE TABLE customers (id INT PRIMARY KEY, email TEXT)";
const CUSTOMER_EMAIL: &str = "CREATE UNIQUE INDEX customers_email ON customers (email)";
const INVOICES: &str = "CREATE TABLE invoices (id INT PRIMARY KEY, customer INT, \
     CONSTRAINT invoices_customer FOREIGN KEY (customer) REFERENCES customers(id))";

#[test]
fn should_refuse_commit_when_a_child_references_the_replaced_row() {
    // Arrange
    let race = Race::new(&[CUSTOMERS, CUSTOMER_EMAIL, INVOICES]);

    // Act
    let committed = race.commit(
        &[
            "INSERT INTO customers VALUES (100, 'a@example.com') ON CONFLICT (email) DO NOTHING",
            "INSERT INTO invoices VALUES (1, 100)",
        ],
        &["INSERT INTO customers VALUES (50, 'a@example.com')"],
    );

    // Assert
    assert_eq!(committed, refused("40001"));
    assert_eq!(
        race.rows("SELECT id FROM customers"),
        [vec![Value::Int64(50)]]
    );
    assert_eq!(race.rows("SELECT id FROM invoices"), [] as [Vec<Value>; 0]);
}

#[test]
fn should_keep_a_child_when_the_retried_action_takes_the_referenced_key() {
    // Arrange
    let race = Race::new(&[CUSTOMERS, CUSTOMER_EMAIL, INVOICES]);

    // Act
    let committed = race.commit(
        &[
            "INSERT INTO customers VALUES (100, 'a@example.com') \
             ON CONFLICT (email) DO UPDATE SET id = excluded.id",
            "INSERT INTO invoices VALUES (1, 100)",
        ],
        &["INSERT INTO customers VALUES (50, 'a@example.com')"],
    );

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(
        race.rows("SELECT id FROM customers"),
        [vec![Value::Int64(100)]]
    );
    assert_eq!(
        race.rows("SELECT id, customer FROM invoices"),
        [vec![Value::Int64(1), Value::Int64(100)]]
    );
}

fn lines_table(action: &str) -> String {
    format!(
        "CREATE TABLE lines (order_id INT, day DATE, product INT, PRIMARY KEY (order_id, day), \
         CONSTRAINT lines_product FOREIGN KEY (product) REFERENCES products(id) ON DELETE {action})"
    )
}

const PRODUCTS: [&str; 2] = [
    "CREATE TABLE products (id INT PRIMARY KEY)",
    "INSERT INTO products VALUES (1), (2)",
];
const LINE_OF_PRODUCT_1: &str = "INSERT INTO lines VALUES (5, '2026-12-23', 1) \
     ON CONFLICT (order_id, day) DO UPDATE SET product = excluded.product";
const LINE_OF_PRODUCT_2: &str = "INSERT INTO lines VALUES (5, '2026-12-23', 2) \
     ON CONFLICT (order_id, day) DO UPDATE SET product = excluded.product";

#[test]
fn should_refuse_commit_when_a_delete_action_changed_the_conflicting_row() {
    // Arrange
    let lines = lines_table("SET NULL");
    let race = Race::new(&[PRODUCTS[0], PRODUCTS[1], &lines]);

    // Act
    let committed = race.commit(
        &[LINE_OF_PRODUCT_1, "DELETE FROM products WHERE id = 1"],
        &[LINE_OF_PRODUCT_2],
    );

    // Assert
    assert_eq!(committed, refused("40001"));
    assert_eq!(
        race.rows("SELECT product FROM lines"),
        [vec![Value::Int64(2)]]
    );
    assert_eq!(
        race.rows("SELECT id FROM products ORDER BY id"),
        [vec![Value::Int64(1)], vec![Value::Int64(2)]]
    );
}

#[test]
fn should_keep_a_row_deleted_that_a_delete_action_removed_before_the_conflict() {
    // Arrange
    let lines = lines_table("CASCADE");
    let race = Race::new(&[PRODUCTS[0], PRODUCTS[1], &lines, DAILY]);

    // Act
    let committed = race.commit(
        &[
            LINE_OF_PRODUCT_1,
            "DELETE FROM products WHERE id = 1",
            COUNT,
        ],
        &[COUNT],
    );

    // Assert
    assert_eq!(committed, Ok(()));
    assert_eq!(
        race.rows("SELECT order_id FROM lines"),
        [] as [Vec<Value>; 0]
    );
    assert_eq!(
        race.rows("SELECT id FROM products"),
        [vec![Value::Int64(2)]]
    );
    assert_eq!(race.rows(COUNTERS), [counter(7, "2026-12-23", 2)]);
}
