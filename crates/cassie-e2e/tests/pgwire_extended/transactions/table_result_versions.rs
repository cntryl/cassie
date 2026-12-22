//! A cached result outlives writes to tables its statement does not read.

use crate::support_wire_sessions::{with_wire_fixture, Rows, WireFixture, WireSession};

const SETUP: [&str; 6] = [
    "CREATE TABLE owners (id INTEGER PRIMARY KEY, name TEXT)",
    "CREATE TABLE orders (id INTEGER PRIMARY KEY, \
     owner_id INTEGER, amount INTEGER, \
     FOREIGN KEY (owner_id) REFERENCES owners (id) ON DELETE CASCADE)",
    "CREATE TABLE unrelated (id INTEGER PRIMARY KEY)",
    "INSERT INTO owners VALUES (1, 'ann'), (2, 'bob')",
    "INSERT INTO orders VALUES (10, 1, 5), (11, 2, 7), (12, 1, 6)",
    "CREATE VIEW owner_totals AS SELECT owners.name, SUM(orders.amount) AS total \
     FROM owners JOIN orders ON orders.owner_id = owners.id GROUP BY owners.name",
];

/// Statements over both tables, each reading them in a different way.
const JOINT_READS: [&str; 5] = [
    "SELECT o.name, SUM(r.amount) FROM owners o JOIN orders r ON r.owner_id = o.id \
     GROUP BY o.name ORDER BY o.name",
    "SELECT name, total FROM owner_totals ORDER BY name",
    "SELECT name, (SELECT MAX(amount) FROM orders WHERE owner_id = owners.id) FROM owners ORDER BY name",
    "WITH big AS (SELECT owner_id, amount FROM orders WHERE amount > 5) \
     SELECT o.name, big.amount FROM owners o JOIN big ON big.owner_id = o.id ORDER BY o.name, 2",
    "SELECT name FROM owners WHERE id IN (SELECT owner_id FROM orders WHERE amount > 0) \
     UNION ALL SELECT CAST(SUM(amount) AS TEXT) FROM orders ORDER BY name",
];

async fn seeded(fixture: &WireFixture, statements: &[&str]) -> WireSession {
    let mut session = fixture.connect().await;
    for statement in statements {
        session.rows(statement).await;
    }
    session
}

/// Runs `sql` and reports its rows and whether they came from the cache.
async fn read(fixture: &WireFixture, session: &mut WireSession, sql: &str) -> (Rows, bool) {
    let before = fixture.result_cache("hits");
    let rows = session.rows(sql).await;
    (rows, fixture.result_cache("hits") > before)
}

/// `sql` before, after a write to `unrelated`, and after `change`.
async fn read_around(
    fixture: &WireFixture,
    session: &mut WireSession,
    sql: &str,
    change: &str,
) -> [(Rows, bool); 3] {
    let first = read(fixture, session, sql).await;
    session
        .rows("INSERT INTO unrelated SELECT COUNT(*) FROM unrelated")
        .await;
    let repeated = read(fixture, session, sql).await;
    session.rows(change).await;
    [first, repeated, read(fixture, session, sql).await]
}

#[test]
fn should_replay_joint_reads_until_a_table_they_read_changes() {
    // Arrange
    let changes = [
        "UPDATE orders SET amount = amount + 3 WHERE id = 12",
        "UPDATE owners SET name = name || '!' WHERE id = 2",
    ];

    // Act
    let reads = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture, &SETUP).await;
        let mut reads = Vec::new();
        for sql in JOINT_READS {
            for change in changes {
                reads.push((sql, read_around(&fixture, &mut session, sql, change).await));
            }
        }
        reads
    });

    // Assert
    for (sql, [first, repeated, changed]) in reads {
        assert_eq!(repeated, (first.0.clone(), true), "{sql}");
        assert!(!changed.1, "{sql}");
        assert_ne!(changed.0, first.0, "{sql}");
    }
}

#[test]
fn should_read_rows_removed_by_a_cascade_or_a_truncate() {
    // Arrange
    let sql = "SELECT COUNT(*) FROM orders";
    let count = |value: &str| vec![vec![Some(value.to_owned())]];

    // Act
    let (cascade, truncate) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture, &SETUP).await;
        let delete = "DELETE FROM owners WHERE id = 1";
        let cascade = read_around(&fixture, &mut session, sql, delete).await;
        let truncate = read_around(&fixture, &mut session, sql, "TRUNCATE orders").await;
        (cascade, truncate)
    });

    // Assert
    assert_eq!(
        cascade.map(|(rows, _)| rows),
        [count("3"), count("3"), count("1")]
    );
    assert_eq!(
        truncate.map(|(rows, _)| rows),
        [count("1"), count("1"), count("0")]
    );
}

#[test]
fn should_read_a_table_recreated_under_the_same_name() {
    // Arrange
    let sql = "SELECT id FROM unrelated_copy";

    // Act
    let reads = with_wire_fixture(|fixture| async move {
        let mut session = seeded(
            &fixture,
            &[
                "CREATE TABLE unrelated_copy (id INTEGER)",
                "INSERT INTO unrelated_copy VALUES (1)",
            ],
        )
        .await;
        let first = session.rows(sql).await;
        for statement in [
            "DROP TABLE unrelated_copy",
            "CREATE TABLE unrelated_copy (id INTEGER)",
        ] {
            session.rows(statement).await;
        }
        (first, session.rows(sql).await)
    });

    // Assert
    assert_eq!(reads, (vec![vec![Some("1".to_owned())]], Vec::new()));
}

#[test]
fn should_read_every_change_to_data_kept_outside_table_rows() {
    // Arrange
    let cases = [
        (
            vec![
                "CREATE TABLE facts (id INTEGER PRIMARY KEY, amount INTEGER) USING columnar",
                "INSERT INTO facts VALUES (1, 5)",
            ],
            "SELECT SUM(amount) FROM facts",
            vec!["INSERT INTO facts VALUES (2, 6)"],
        ),
        (
            vec![
                "CREATE TABLE docs (id INTEGER PRIMARY KEY, body TEXT)",
                "CREATE INDEX docs_body ON docs USING fulltext (body)",
                "INSERT INTO docs VALUES (1, 'red fox')",
            ],
            "SELECT id FROM docs WHERE search(body, 'fox') ORDER BY id",
            vec!["INSERT INTO docs VALUES (2, 'grey fox')"],
        ),
        (
            vec![
                "CREATE TABLE events (id INTEGER PRIMARY KEY, kind TEXT, event_at TIMESTAMP)",
                "CREATE ROLLUP hourly ON events USING time_bucket('1 hour', event_at) \
                 GROUP BY kind AGGREGATES COUNT(*) AS total",
                "INSERT INTO events VALUES (1, 'a', '2026-01-01 10:00:00')",
            ],
            "SELECT kind, COUNT(*) FROM events GROUP BY kind",
            vec!["INSERT INTO events VALUES (2, 'a', '2026-01-01 10:30:00')"],
        ),
        (
            vec![
                "CREATE TABLE source (id INTEGER PRIMARY KEY)",
                "INSERT INTO source VALUES (1)",
                "CREATE MATERIALIZED VIEW copied AS SELECT id FROM source",
            ],
            "SELECT id FROM copied ORDER BY id",
            vec![
                "INSERT INTO source VALUES (2)",
                "REFRESH MATERIALIZED VIEW copied",
            ],
        ),
    ];

    // Act
    let reads = with_wire_fixture(|fixture| async move {
        let mut reads = Vec::new();
        for (setup, sql, changes) in cases {
            let mut session = seeded(&fixture, &setup).await;
            let first = session.rows(sql).await;
            session.rows(sql).await;
            for change in changes {
                session.rows(change).await;
            }
            reads.push((sql, first, session.rows(sql).await));
        }
        reads
    });

    // Assert
    for (sql, first, changed) in reads {
        assert!(!first.is_empty(), "{sql}");
        assert_ne!(first, changed, "{sql}");
    }
}

#[test]
fn should_keep_one_result_for_a_statement_over_a_busy_table() {
    // Arrange
    let sql = "SELECT COUNT(*) FROM unrelated";

    // Act
    let entries = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture, &SETUP).await;
        session.rows("SELECT name FROM owners").await;
        for id in 0..5 {
            session
                .rows(&format!("INSERT INTO unrelated VALUES ({id})"))
                .await;
            session.rows(sql).await;
        }
        fixture.result_cache("entries")
    });

    // Assert
    assert_eq!(entries, 2);
}

#[test]
fn should_never_replay_behind_a_finished_commit_while_others_commit() {
    // Arrange
    const ROUNDS: i32 = 60;
    let sql = "SELECT amount FROM orders WHERE id = 10";

    // Act
    let (reads, replayed) = with_wire_fixture(|fixture| async move {
        let mut session = seeded(&fixture, &SETUP).await;
        let mut others = tokio::task::JoinSet::new();
        for writer in 0..3 {
            let mut other = fixture.connect().await;
            others.spawn(async move {
                for round in 0..ROUNDS {
                    let id = writer * ROUNDS + round;
                    other
                        .rows(&format!("INSERT INTO unrelated VALUES ({id})"))
                        .await;
                }
            });
        }
        let before = fixture.result_cache("hits");
        let mut reads = Vec::new();
        for round in 0..ROUNDS {
            session
                .rows(&format!("UPDATE orders SET amount = {round} WHERE id = 10"))
                .await;
            reads.push([session.rows(sql).await, session.rows(sql).await]);
        }
        while let Some(finished) = others.join_next().await {
            finished.expect("unrelated writer");
        }
        (reads, fixture.result_cache("hits") - before)
    });

    // Assert
    for (round, read) in (0..ROUNDS).zip(reads) {
        let current = vec![vec![Some(round.to_string())]];
        assert_eq!(read, [current.clone(), current], "round {round}");
    }
    assert_eq!(
        replayed, 60,
        "every second read replays beside other commits"
    );
}
