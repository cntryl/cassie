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
