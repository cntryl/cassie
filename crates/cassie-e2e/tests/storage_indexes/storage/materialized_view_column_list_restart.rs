//! A column list of a materialized view names the declared columns of `*`, also
//! after `REFRESH` and a restart (#2182). Expected rows are PostgreSQL 18.6's.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

use super::support_sql as support;

fn open(path: &str) -> (Cassie, CassieSession) {
    let cassie = support::new_local_cassie(path).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    (cassie, session)
}

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"))
        .rows()
        .to_vec()
}

#[test]
fn should_read_a_listed_view_over_star_after_a_restart() {
    // Arrange
    let path = support::data_dir("matview-column-list-restart");
    let (cassie, session) = open(&path);
    for sql in [
        "CREATE TABLE plain (a INT, b INT)",
        "INSERT INTO plain VALUES (1, 2)",
        "CREATE MATERIALIZED VIEW mv (x, y) AS SELECT * FROM plain",
    ] {
        let _ = run(&cassie, &session, sql);
    }
    drop(session);
    drop(cassie);

    // Act
    let (cassie, session) = open(&path);
    let restarted = run(&cassie, &session, "SELECT x, y FROM mv");
    let _ = run(&cassie, &session, "INSERT INTO plain VALUES (3, 4)");
    let _ = run(&cassie, &session, "REFRESH MATERIALIZED VIEW mv");
    let refreshed = run(&cassie, &session, "SELECT x, y FROM mv ORDER BY x");

    // Assert
    assert_eq!(restarted, [[Value::Int64(1), Value::Int64(2)]]);
    assert_eq!(
        refreshed,
        [
            [Value::Int64(1), Value::Int64(2)],
            [Value::Int64(3), Value::Int64(4)]
        ]
    );
    drop(session);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2401, #2508 and #2613.
#[test]
fn should_keep_the_original_materialized_view_columns_after_renaming_then_restarting() {
    // Arrange
    let path = support::data_dir("matview-renamed-source-restart");
    let (cassie, session) = open(&path);
    for sql in [
        r#"CREATE TABLE src ("Num" INT, num INT)"#,
        "INSERT INTO src VALUES (1, 2)",
        "CREATE MATERIALIZED VIEW mv AS SELECT * FROM src",
        r#"ALTER TABLE src RENAME COLUMN "Num" TO moved"#,
        "ALTER TABLE src RENAME TO live",
        r#"ALTER TABLE live ADD COLUMN "Num" INT DEFAULT 99"#,
        "CREATE TABLE src (num INT)",
        "UPDATE live SET moved = 7",
    ] {
        let _ = run(&cassie, &session, sql);
    }
    drop(session);
    drop(cassie);

    // Act
    let (cassie, session) = open(&path);
    let _ = run(&cassie, &session, "REFRESH MATERIALIZED VIEW mv");
    let rows = run(&cassie, &session, r#"SELECT "Num", num FROM mv"#);

    // Assert
    assert_eq!(rows, [[Value::Int64(7), Value::Int64(2)]]);
    drop(session);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}
