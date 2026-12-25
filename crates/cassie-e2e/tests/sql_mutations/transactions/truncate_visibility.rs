//! What a transaction sees of a table that it has truncated (#2598).
//!
//! `TRUNCATE` removes every committed row for the transaction, also the rows
//! that its REPEATABLE READ snapshot holds.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

const LEVELS: [&str; 2] = ["READ COMMITTED", "REPEATABLE READ"];

fn cassie(storage: &str) -> Cassie {
    let cassie = super::super::support_sql::new_in_memory_cassie().expect("create Cassie");
    cassie.startup().expect("start Cassie");
    let owner = session(&cassie);
    for sql in [
        &format!("CREATE TABLE t (id INT PRIMARY KEY, n INT, body TEXT) {storage}"),
        "CREATE INDEX t_n ON t (n)",
        "INSERT INTO t VALUES (1, 10, 'old'), (2, 20, 'old')",
        "CREATE TABLE src (id INT PRIMARY KEY, n INT)",
        "INSERT INTO src VALUES (1, 1), (2, 2), (3, 3)",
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

/// Begins a transaction whose snapshot holds the two old rows.
fn begin(cassie: &Cassie, level: &str) -> CassieSession {
    let owner = session(cassie);
    run(cassie, &owner, &format!("BEGIN ISOLATION LEVEL {level}"));
    assert_eq!(
        numbers(cassie, &owner, "SELECT id FROM t ORDER BY id"),
        [1, 2]
    );
    owner
}

/// The integers of all result rows, one after the other.
fn numbers(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<i64> {
    run(cassie, session, sql)
        .into_iter()
        .flatten()
        .map(|value| match value {
            Value::Int64(value) => value,
            other => panic!("{sql}: not an integer: {other:?}"),
        })
        .collect()
}

const READS: [(&str, &[i64]); 9] = [
    ("SELECT id, n FROM t ORDER BY id", &[1, 5]),
    ("SELECT id FROM t WHERE id = 1", &[1]),
    ("SELECT id FROM t WHERE id = 2", &[]),
    ("SELECT id FROM t WHERE n = 10", &[]),
    ("SELECT id FROM t WHERE n > 1 ORDER BY n LIMIT 5", &[1]),
    (
        "SELECT count(*), sum(n)::int, max(n), min(id) FROM t",
        &[1, 5, 5, 1],
    ),
    ("SELECT id FROM t WHERE body = 'old'", &[]),
    (
        "SELECT s.id FROM src s JOIN t ON t.id = s.id ORDER BY s.id",
        &[1],
    ),
    (
        "SELECT s.id FROM src s WHERE NOT EXISTS (SELECT 1 FROM t WHERE t.id = s.id) ORDER BY s.id",
        &[2, 3],
    ),
];

#[test]
fn should_hide_truncated_rows_from_each_read_of_the_transaction() {
    for storage in ["", "USING columnar"] {
        for level in LEVELS {
            // Arrange
            let cassie = cassie(storage);
            let owner = begin(&cassie, level);

            // Act
            run(&cassie, &owner, "TRUNCATE t");
            let emptied = numbers(&cassie, &owner, "SELECT count(*), count(n) FROM t");
            run(&cassie, &owner, "INSERT INTO t VALUES (1, 5, 'new')");

            // Assert
            assert_eq!(emptied, [0, 0], "{level} {storage}");
            for (sql, expected) in READS {
                let found = numbers(&cassie, &owner, sql);
                assert_eq!(found, expected, "{level} {storage}: {sql}");
            }
        }
    }
}

#[test]
fn should_commit_every_row_of_a_rebuild_after_truncate() {
    for level in LEVELS {
        // Arrange
        let cassie = cassie("");
        let owner = begin(&cassie, level);
        run(&cassie, &owner, "TRUNCATE t");

        // Act
        run(
            &cassie,
            &owner,
            "INSERT INTO t (id, n) SELECT s.id, s.n FROM src s
             WHERE NOT EXISTS (SELECT 1 FROM t WHERE t.id = s.id)",
        );
        run(
            &cassie,
            &owner,
            "INSERT INTO src SELECT 99, count(*) FROM t",
        );
        run(&cassie, &owner, "COMMIT");

        // Assert
        let reader = session(&cassie);
        let rebuilt = numbers(&cassie, &reader, "SELECT id, n FROM t ORDER BY id");
        let counted = numbers(&cassie, &reader, "SELECT n FROM src WHERE id = 99");
        assert_eq!(rebuilt, [1, 1, 2, 2, 3, 3], "{level}");
        assert_eq!(counted, [3], "{level}");
    }
}

#[test]
fn should_write_beside_truncated_rows_without_a_conflict() {
    for level in LEVELS {
        // Arrange
        let cassie = cassie("");
        let owner = begin(&cassie, level);
        run(&cassie, &owner, "TRUNCATE t");

        // Act
        let updated = numbers(&cassie, &owner, "UPDATE t SET n = n + 1 RETURNING id");
        let deleted = numbers(&cassie, &owner, "DELETE FROM t RETURNING id");
        let merged = cassie
            .execute_sql(
                &owner,
                "MERGE INTO t USING src s ON t.id = s.id
                 WHEN MATCHED THEN UPDATE SET n = -1
                 WHEN NOT MATCHED THEN INSERT (id, n) VALUES (s.id, s.n)",
                vec![],
            )
            .expect("merge");
        let changed = numbers(
            &cassie,
            &owner,
            "UPDATE t SET n = 6 WHERE id = 1 RETURNING id",
        );
        run(&cassie, &owner, "DELETE FROM t WHERE id = 2");
        run(&cassie, &owner, "COMMIT");

        // Assert
        let reader = session(&cassie);
        assert_eq!((updated.len(), deleted.len()), (0, 0), "{level}");
        assert_eq!(merged.command(), "MERGE 3", "{level}");
        assert_eq!(changed, [1], "{level}");
        assert_eq!(
            numbers(&cassie, &reader, "SELECT id, n FROM t ORDER BY id"),
            [1, 6, 3, 3],
            "{level}"
        );
    }
}

#[test]
fn should_show_truncated_rows_again_after_a_rollback_to_a_savepoint() {
    for level in LEVELS {
        // Arrange
        let cassie = cassie("");
        let owner = begin(&cassie, level);
        run(&cassie, &owner, "SAVEPOINT s");
        run(&cassie, &owner, "TRUNCATE t");
        let truncated = numbers(&cassie, &owner, "SELECT id FROM t ORDER BY id");

        // Act
        run(&cassie, &owner, "ROLLBACK TO SAVEPOINT s");
        let restored = numbers(
            &cassie,
            &owner,
            "SELECT id FROM t WHERE n >= 10 ORDER BY id",
        );
        run(&cassie, &owner, "UPDATE t SET n = 11 WHERE id = 1");
        run(&cassie, &owner, "COMMIT");

        // Assert
        let reader = session(&cassie);
        assert_eq!(truncated.len(), 0, "{level}");
        assert_eq!(restored, [1, 2], "{level}");
        assert_eq!(
            numbers(&cassie, &reader, "SELECT id, n FROM t ORDER BY id"),
            [1, 11, 2, 20],
            "{level}"
        );
    }
}

#[test]
fn should_hide_a_row_committed_after_the_snapshot_given_a_later_truncate() {
    for level in LEVELS {
        // Arrange
        let cassie = cassie("");
        let owner = begin(&cassie, level);
        let other = session(&cassie);
        run(&cassie, &other, "INSERT INTO t VALUES (7, 70, 'late')");

        // Act
        run(&cassie, &owner, "TRUNCATE t");
        let found = numbers(&cassie, &owner, "SELECT id FROM t");
        let by_key = numbers(&cassie, &owner, "SELECT id FROM t WHERE id = 7");
        run(&cassie, &owner, "COMMIT");

        // Assert
        let reader = session(&cassie);
        assert_eq!((found.len(), by_key.len()), (0, 0), "{level}");
        assert_eq!(
            numbers(&cassie, &reader, "SELECT count(*) FROM t"),
            [0],
            "{level}"
        );
    }
}

#[test]
fn should_keep_other_tables_in_the_snapshot_of_a_transaction_that_truncates() {
    // Arrange
    let cassie = cassie("");
    let owner = begin(&cassie, "REPEATABLE READ");
    let other = session(&cassie);
    run(&cassie, &owner, "TRUNCATE t");

    // Act
    run(&cassie, &other, "INSERT INTO src VALUES (4, 4)");
    run(&cassie, &other, "DELETE FROM src WHERE id = 1");
    let found = numbers(&cassie, &owner, "SELECT id FROM src ORDER BY id");

    // Assert
    assert_eq!(found, [1, 2, 3]);
}
