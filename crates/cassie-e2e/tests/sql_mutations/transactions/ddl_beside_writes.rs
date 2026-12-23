//! A schema change publishes while other tables are being written.
//!
//! A committed write moves the row count and the maintenance state of its
//! table. Those are not definitions, so they conflict only with a pending
//! schema change that depends on the rows of the same table.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;
use cassie_runtime::CassieError;

fn cassie() -> Cassie {
    let cassie = super::support_sql::new_in_memory_cassie().expect("create Cassie");
    cassie.startup().expect("start Cassie");
    let owner = session(&cassie);
    for sql in [
        "CREATE TABLE accounts (id INT PRIMARY KEY, k INT, note TEXT)",
        "INSERT INTO accounts VALUES (1, 10, 'a'), (2, 20, 'b')",
        "CREATE INDEX accounts_note ON accounts (note)",
        "CREATE TABLE orders (id INT PRIMARY KEY, k INT, account_id INT REFERENCES accounts(id))",
        "INSERT INTO orders VALUES (1, 1, 1), (2, 2, 2)",
        "CREATE TABLE audit (id INT PRIMARY KEY, k INT)",
        "INSERT INTO audit VALUES (1, 1), (2, 2)",
    ] {
        run(&cassie, &owner, sql);
    }
    cassie
}

fn session(cassie: &Cassie) -> CassieSession {
    cassie.create_session("tester", None)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"))
        .rows()
        .to_vec()
}

/// Stages `change`, commits `write` in another session, then commits.
fn publish_beside(cassie: &Cassie, change: &str, write: &str) -> Result<(), CassieError> {
    let owner = session(cassie);
    run(cassie, &owner, "BEGIN");
    run(cassie, &owner, change);
    run(cassie, &session(cassie), write);
    cassie.execute_sql(&owner, "COMMIT", vec![]).map(|_| ())
}

/// The SQLSTATE of each change staged beside `write`, on a fresh database.
fn outcomes(changes: &[&str], write: &str) -> Vec<String> {
    changes
        .iter()
        .map(|change| {
            let outcome = publish_beside(&cassie(), change, write)
                .map_or_else(|error| error.sql_state().to_string(), |()| "ok".to_owned());
            format!("{change}: {outcome}")
        })
        .collect()
}

fn expected(changes: &[&str], outcome: &str) -> Vec<String> {
    changes
        .iter()
        .map(|change| format!("{change}: {outcome}"))
        .collect()
}

#[test]
fn should_publish_schema_changes_while_another_table_is_written() {
    // Arrange
    let changes = [
        "ALTER TABLE accounts ADD COLUMN extra INT",
        "ALTER TABLE accounts ADD COLUMN extra INT DEFAULT 7",
        "ALTER TABLE accounts DROP COLUMN note",
        "ALTER TABLE accounts RENAME COLUMN note TO remark",
        "ALTER TABLE accounts ALTER COLUMN k TYPE BIGINT USING k::BIGINT",
        "CREATE INDEX accounts_k ON accounts (k)",
        "DROP INDEX accounts_note",
        "CREATE TABLE copied AS SELECT id, k FROM accounts",
        "CREATE TABLE fresh (id INT PRIMARY KEY)",
        "DROP TABLE orders",
        "CREATE TYPE mood AS ENUM ('sad', 'ok')",
        "CREATE DOMAIN positive AS INT CHECK (VALUE > 0)",
    ];

    // Act
    let published = outcomes(&changes, "UPDATE audit SET k = k + 1 WHERE id = 1");

    // Assert
    assert_eq!(published, expected(&changes, "ok"));
}

#[test]
fn should_change_a_referenced_table_while_its_children_are_written() {
    // Arrange
    let changes = [
        "ALTER TABLE accounts ADD COLUMN extra INT",
        "ALTER TABLE accounts DROP COLUMN note",
        "CREATE INDEX accounts_k ON accounts (k)",
    ];

    // Act
    let published = outcomes(&changes, "INSERT INTO orders VALUES (3, 3, 2)");

    // Assert
    assert_eq!(published, expected(&changes, "ok"));
}

#[test]
fn should_keep_the_write_that_a_schema_change_passed() {
    // Arrange
    let cassie = cassie();
    let reader = session(&cassie);

    // Act
    publish_beside(
        &cassie,
        "ALTER TABLE accounts ADD COLUMN extra INT DEFAULT 7",
        "INSERT INTO audit VALUES (3, 3)",
    )
    .expect("the written table has no part in the change");

    // Assert
    let count = |table: &str| run(&cassie, &reader, &format!("SELECT count(*) FROM {table}"));
    assert_eq!(count("audit"), [[Value::Int64(3)]]);
    assert_eq!(
        run(
            &cassie,
            &reader,
            "SELECT id, extra FROM accounts ORDER BY id"
        ),
        [
            [Value::Int64(1), Value::Int64(7)],
            [Value::Int64(2), Value::Int64(7)]
        ]
    );
    let stats = |table: &str| {
        cassie
            .catalog
            .get_cardinality_stats(table)
            .map(|stats| stats.row_count)
    };
    assert_eq!(stats("postgres.public.audit"), Some(3));
    assert_eq!(stats("postgres.public.accounts"), Some(2));
}

#[test]
fn should_retry_a_schema_change_whose_own_table_was_written() {
    // Arrange
    let changes = [
        "ALTER TABLE accounts ADD COLUMN extra INT DEFAULT 7",
        "ALTER TABLE accounts ALTER COLUMN k TYPE BIGINT USING k::BIGINT",
        "CREATE INDEX accounts_k ON accounts (k)",
    ];

    // Act
    let refused = outcomes(&changes, "INSERT INTO accounts VALUES (3, 30, 'c')");

    // Assert
    assert_eq!(refused, expected(&changes, "40001"));
}

#[test]
fn should_retry_a_new_foreign_key_whose_parent_lost_a_row() {
    // Arrange
    let changes =
        ["ALTER TABLE accounts ADD CONSTRAINT audited FOREIGN KEY (id) REFERENCES audit(id)"];

    // Act
    let refused = outcomes(&changes, "DELETE FROM audit WHERE id = 2");

    // Assert
    assert_eq!(refused, expected(&changes, "40001"));
}

#[test]
fn should_retry_a_new_type_of_a_referenced_key_when_a_child_was_written() {
    // Arrange
    let changes = ["ALTER TABLE accounts ALTER COLUMN id TYPE BIGINT USING id::BIGINT"];

    // Act
    let refused = outcomes(&changes, "INSERT INTO orders VALUES (3, 3, 2)");

    // Assert
    assert_eq!(refused, expected(&changes, "40001"));
}

#[test]
fn should_retry_a_truncate_with_a_schema_change_when_its_table_was_written() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie);
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "TRUNCATE TABLE audit");
    run(&cassie, &owner, "ALTER TABLE accounts ADD COLUMN extra INT");
    run(
        &cassie,
        &session(&cassie),
        "INSERT INTO audit VALUES (3, 3)",
    );

    // Act
    let committed = cassie.execute_sql(&owner, "COMMIT", vec![]);

    // Assert
    let error = committed.expect_err("the truncate must not delete the new row");
    assert_eq!(error.sql_state(), "40001", "{error}");
    let rows = run(&cassie, &session(&cassie), "SELECT count(*) FROM audit");
    assert_eq!(rows, [[Value::Int64(3)]]);
}

#[test]
fn should_publish_a_schema_change_with_rows_beside_a_write_to_the_same_table() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie);
    let other = session(&cassie);
    run(&cassie, &owner, "BEGIN");
    run(&cassie, &owner, "ALTER TABLE accounts ADD COLUMN extra INT");
    run(&cassie, &owner, "INSERT INTO audit VALUES (10, 10)");
    run(&cassie, &other, "INSERT INTO audit VALUES (3, 3)");

    // Act
    run(&cassie, &owner, "COMMIT");

    // Assert
    let ids = run(&cassie, &other, "SELECT id FROM audit ORDER BY id");
    assert_eq!(ids, [1, 2, 3, 10].map(|id| vec![Value::Int64(id)]));
    let stats = cassie
        .catalog
        .get_cardinality_stats("postgres.public.audit");
    assert_eq!(stats.map(|stats| stats.row_count), Some(4));
}

#[test]
fn should_retry_a_changed_domain_when_a_table_that_uses_it_was_written() {
    // Arrange
    let cassie = cassie();
    let owner = session(&cassie);
    for sql in [
        "CREATE DOMAIN amount AS INT",
        "CREATE TABLE payments (id INT PRIMARY KEY, paid amount)",
    ] {
        run(&cassie, &owner, sql);
    }

    // Act
    let refused = publish_beside(
        &cassie,
        "ALTER DOMAIN amount ADD CONSTRAINT positive CHECK (VALUE > 0)",
        "INSERT INTO payments VALUES (1, -5)",
    );

    // Assert
    let error = refused.expect_err("the new row breaks the new constraint");
    assert_eq!(error.sql_state(), "40001", "{error}");
}
