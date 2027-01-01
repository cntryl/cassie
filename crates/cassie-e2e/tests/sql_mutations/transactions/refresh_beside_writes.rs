//! A materialized view shows its query as of the refresh, so a row that
//! another session commits while the refresh runs does not fail it.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

const INSERT_ELSEWHERE: &str = "INSERT INTO other VALUES (1)";
const INSERT_INTO_SOURCE: &str = "INSERT INTO source VALUES (3, 30)";

fn cassie() -> Cassie {
    let cassie = super::support_sql::new_in_memory_cassie().expect("create Cassie");
    cassie.startup().expect("start Cassie");
    let owner = session(&cassie);
    for sql in [
        "CREATE TABLE source (id INT PRIMARY KEY, qty INT)",
        "CREATE TABLE other (id INT PRIMARY KEY)",
        "INSERT INTO source VALUES (1, 10)",
        "CREATE MATERIALIZED VIEW totals AS SELECT count(*) AS n, sum(qty) AS qty FROM source",
        "INSERT INTO source VALUES (2, 20)",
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

/// Refreshes the view in a transaction, runs `write` in another session and
/// commits. Returns the state of the commit and the count the view then shows.
fn refresh_beside(cassie: &Cassie, write: &str) -> (&'static str, Value) {
    let refresher = session(cassie);
    run(cassie, &refresher, "BEGIN");
    run(cassie, &refresher, "REFRESH MATERIALIZED VIEW totals");
    run(cassie, &session(cassie), write);
    let state = cassie
        .execute_sql(&refresher, "COMMIT", vec![])
        .map_or_else(|error| error.sql_state(), |_| "ok");
    let shown = run(cassie, &session(cassie), "SELECT n FROM totals");
    (state, shown[0][0].clone())
}

/// Refs #2774.
#[test]
fn should_commit_a_refresh_after_another_session_wrote_to_an_unrelated_table() {
    // Arrange
    let cassie = cassie();

    // Act
    let outcome = refresh_beside(&cassie, INSERT_ELSEWHERE);

    // Assert
    assert_eq!(outcome, ("ok", Value::Int64(2)));
}

/// Refs #2774.
#[test]
fn should_commit_a_refresh_after_another_session_wrote_to_its_source() {
    // Arrange
    let cassie = cassie();

    // Act
    let outcome = refresh_beside(&cassie, INSERT_INTO_SOURCE);

    // Assert
    assert_eq!(outcome, ("ok", Value::Int64(2)));
}

/// Refs #2774.
#[test]
fn should_show_the_later_source_row_after_the_next_refresh() {
    // Arrange
    let cassie = cassie();
    refresh_beside(&cassie, INSERT_INTO_SOURCE);

    // Act
    run(
        &cassie,
        &session(&cassie),
        "REFRESH MATERIALIZED VIEW totals",
    );

    // Assert
    let shown = run(&cassie, &session(&cassie), "SELECT n FROM totals");
    assert_eq!(shown, vec![vec![Value::Int64(3)]]);
}

/// Refs #2774.
#[test]
fn should_keep_the_stale_mark_of_a_source_write_that_the_refresh_missed() {
    // Arrange
    let cassie = cassie();

    // Act
    refresh_beside(&cassie, INSERT_INTO_SOURCE);

    // Assert
    let stored = |cassie: &Cassie| {
        let view = cassie
            .catalog
            .get_materialized_projection("postgres.public.totals")
            .expect("the record of the view");
        (view.freshness.as_str().to_owned(), view.lag)
    };
    assert_eq!(stored(&cassie), ("stale".to_owned(), 1));
}

/// Refs #2774.
#[test]
fn should_commit_a_refresh_beside_several_writes_to_its_source() {
    // Arrange
    let cassie = cassie();
    let refresher = session(&cassie);
    run(&cassie, &refresher, "BEGIN");
    run(&cassie, &refresher, "REFRESH MATERIALIZED VIEW totals");
    for id in 3..6 {
        let insert = format!("INSERT INTO source VALUES ({id}, 1)");
        run(&cassie, &session(&cassie), &insert);
    }

    // Act
    let commit = cassie.execute_sql(&refresher, "COMMIT", vec![]);

    // Assert
    assert!(commit.is_ok(), "{commit:?}");
}

/// Refs #2774.
#[test]
fn should_refuse_a_refresh_after_another_session_changed_or_refreshed() {
    // Arrange
    let changes = [
        "ALTER TABLE source RENAME COLUMN qty TO amount",
        "REFRESH MATERIALIZED VIEW totals",
        "DROP MATERIALIZED VIEW totals",
    ];

    // Act
    let states = changes.map(|change| {
        let cassie = cassie();
        let refresher = session(&cassie);
        run(&cassie, &refresher, "BEGIN");
        run(&cassie, &refresher, "REFRESH MATERIALIZED VIEW totals");
        run(&cassie, &session(&cassie), change);
        cassie
            .execute_sql(&refresher, "COMMIT", vec![])
            .map_or_else(|error| error.sql_state(), |_| "ok")
    });

    // Assert
    assert_eq!(states, ["40001"; 3]);
}

/// Refs #2774. The other statement of the block still depends on the rows.
#[test]
fn should_refuse_a_block_whose_other_statement_missed_a_write() {
    // Arrange
    let cases = [
        (
            "CREATE UNIQUE INDEX one_qty ON source (qty)",
            "INSERT INTO source VALUES (3, 20)",
        ),
        (
            "ALTER TABLE other ADD CONSTRAINT known FOREIGN KEY (id) REFERENCES source (id)",
            "DELETE FROM source WHERE id = 1",
        ),
        ("TRUNCATE source", INSERT_INTO_SOURCE),
        (
            "ALTER TABLE source ADD COLUMN extra INT DEFAULT 5",
            INSERT_INTO_SOURCE,
        ),
    ];

    // Act
    let committed = cases
        .into_iter()
        .filter(|(statement, write)| {
            let cassie = cassie();
            let refresher = session(&cassie);
            run(&cassie, &refresher, "BEGIN");
            run(&cassie, &refresher, "REFRESH MATERIALIZED VIEW totals");
            run(&cassie, &refresher, statement);
            run(&cassie, &session(&cassie), write);
            let commit = cassie.execute_sql(&refresher, "COMMIT", vec![]);
            commit.is_ok()
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(committed, Vec::<(&str, &str)>::new());
}

/// Refs #2774. The rows move to a new output with a copy of each index.
#[test]
fn should_commit_a_refresh_of_an_indexed_view_beside_writes() {
    // Arrange
    let indexes = [
        "CREATE INDEX by_qty ON listed (qty)",
        "CREATE UNIQUE INDEX by_id ON listed (id)",
    ];

    // Act
    let mut outcomes = Vec::new();
    for index in indexes {
        for write in [INSERT_ELSEWHERE, INSERT_INTO_SOURCE] {
            let cassie = cassie();
            let refresher = session(&cassie);
            run(
                &cassie,
                &refresher,
                "CREATE MATERIALIZED VIEW listed AS SELECT id, qty FROM source",
            );
            run(&cassie, &refresher, index);
            run(&cassie, &refresher, "INSERT INTO source VALUES (4, 40)");
            run(&cassie, &refresher, "BEGIN");
            run(&cassie, &refresher, "REFRESH MATERIALIZED VIEW listed");
            run(&cassie, &session(&cassie), write);
            let state = cassie
                .execute_sql(&refresher, "COMMIT", vec![])
                .map_or_else(|error| error.sql_state(), |_| "ok");
            let found = run(
                &cassie,
                &refresher,
                "SELECT (SELECT count(*) FROM listed), id FROM listed WHERE qty = 40 AND id = 4",
            );
            run(&cassie, &refresher, "REFRESH MATERIALIZED VIEW listed");
            outcomes.push((state, found));
        }
    }

    // Assert
    let expected = ("ok", vec![vec![Value::Int64(3), Value::Int64(4)]]);
    assert_eq!(outcomes, vec![expected; 4]);
}
