//! A join the typed star paths cannot answer as the row path does goes to it.
use super::star_tests::answer;
use crate::app::{Cassie, CassieSession};
use crate::types::Value;

const JOIN: &str = "FROM a a1 JOIN b b1 ON b1.k = a1.k";

/// Keys 1 and 9 join once each, and `top()` reads the 5 stored in `pt`.
fn fixture() -> (Cassie, CassieSession) {
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE pt (v INT)",
        "CREATE TABLE a (k INT, doc TEXT)",
        "CREATE TABLE b (k INT)",
        "INSERT INTO pt VALUES (5)",
        "INSERT INTO a VALUES (1, '{\"x\":1,\"y\":2}'), (9, '{\"x\":1,\"y\":2}')",
        "INSERT INTO b VALUES (1), (9)",
        "CREATE FUNCTION top() RETURNS INT AS '(SELECT max(v) FROM pt)'",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    (cassie, session)
}

fn rows(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .expect("query")
        .rows()
        .to_vec()
}

#[test]
fn should_call_a_subquery_routine_in_the_filters_of_a_join_aggregate() {
    // Arrange
    let (cassie, session) = fixture();
    let filtered = format!("SELECT COUNT(*) {JOIN} WHERE a1.k < top()");
    let modified = format!("SELECT COUNT(*) FILTER (WHERE a1.k < top()) {JOIN}");

    // Act
    let filtered = rows(&cassie, &session, &filtered);
    let modified = rows(&cassie, &session, &modified);

    // Assert
    assert_eq!(filtered, [vec![Value::Int64(1)]]);
    assert_eq!(modified, [vec![Value::Int64(1)]]);
}

#[test]
fn should_call_a_subquery_routine_in_the_filter_of_a_grouped_join_aggregate() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = format!("SELECT a1.k, COUNT(*) {JOIN} WHERE a1.k < top() GROUP BY a1.k");

    // Act
    let found = rows(&cassie, &session, &sql);

    // Assert
    assert_eq!(found, [vec![Value::Int64(1), Value::Int64(1)]]);
}

#[test]
fn should_return_one_row_for_each_object_key_of_a_join_aggregate() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = format!("SELECT json_object_keys(MAX(a1.doc)::json) {JOIN}");

    // Act
    let found = rows(&cassie, &session, &sql);

    // Assert
    assert_eq!(
        found,
        [
            vec![Value::String("x".to_owned())],
            vec![Value::String("y".to_owned())]
        ]
    );
}

#[test]
fn should_order_a_grouped_join_by_an_aggregate_that_calls_a_subquery_routine() {
    // Arrange
    let (cassie, session) = fixture();
    let sql =
        format!("SELECT a1.k {JOIN} GROUP BY a1.k ORDER BY COUNT(*) FILTER (WHERE a1.k < top())");

    // Act
    let found = rows(&cassie, &session, &sql);

    // Assert
    assert_eq!(found, [vec![Value::Int64(9)], vec![Value::Int64(1)]]);
}

#[test]
fn should_keep_a_grouped_join_with_a_subquery_in_having_on_the_typed_path() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = format!(
        "SELECT a1.k, COUNT(*) {JOIN} GROUP BY a1.k HAVING MAX(a1.k) > (SELECT MAX(v) FROM pt)"
    );

    // Act
    let (found, joins) = answer(&cassie, &session, &sql);

    // Assert
    assert_eq!(found, [vec![Value::Int64(9), Value::Int64(1)]]);
    assert_eq!(joins, 0);
}
