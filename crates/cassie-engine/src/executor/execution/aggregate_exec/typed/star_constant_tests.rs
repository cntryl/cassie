//! A join select without an aggregate answers once per match, never once per
//! statement.
use super::star_tests::answer;
use crate::app::{Cassie, CassieSession};
use crate::types::Value;

const TWO: &str = "FROM a a1 JOIN b b1 ON b1.k = a1.k";
const THREE: &str = "FROM a a1 JOIN b b1 ON b1.k = a1.k JOIN c c1 ON c1.k = a1.k";
const FOUR: &str = "FROM a a1 JOIN b b1 ON b1.k = a1.k JOIN c c1 ON c1.k = a1.k \
    JOIN d d1 ON d1.k = a1.k";

/// `a` holds three rows of key 1; `b`, `c` and `d` hold one each.
fn fixture() -> (Cassie, CassieSession) {
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE a (k INT)",
        "CREATE TABLE b (k INT)",
        "CREATE TABLE c (k INT)",
        "CREATE TABLE d (k INT)",
        "INSERT INTO a VALUES (1), (1), (1)",
        "INSERT INTO b VALUES (1)",
        "INSERT INTO c VALUES (1)",
        "INSERT INTO d VALUES (1)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    (cassie, session)
}

fn rows(
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
    params: Vec<Value>,
) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, params)
        .expect("query")
        .rows()
        .to_vec()
}

fn constant_lists() -> Vec<(&'static str, Vec<Value>, Vec<Value>)> {
    vec![
        ("1", vec![], vec![Value::Int64(1)]),
        ("$1", vec![Value::Int64(7)], vec![Value::Int64(7)]),
        ("NULL", vec![], vec![Value::Null]),
        ("lower('A')", vec![], vec![Value::String("a".to_owned())]),
        ("1 + 1", vec![], vec![Value::Int64(2)]),
        (
            "1, 'x', NULL",
            vec![],
            vec![Value::Int64(1), Value::String("x".to_owned()), Value::Null],
        ),
    ]
}

#[test]
fn should_return_no_row_when_a_constant_join_select_matches_nothing() {
    // Arrange
    let (cassie, session) = fixture();

    for from in [TWO, THREE, FOUR] {
        for (list, params, _) in constant_lists() {
            let sql = format!("SELECT {list} {from} WHERE a1.k = 7");

            // Act
            let found = rows(&cassie, &session, &sql, params);

            // Assert
            assert_eq!(found, Vec::<Vec<Value>>::new(), "{sql}");
        }
    }
}

#[test]
fn should_return_one_row_for_each_match_of_a_constant_join_select() {
    // Arrange
    let (cassie, session) = fixture();

    for from in [TWO, THREE, FOUR] {
        for (list, params, row) in constant_lists() {
            let sql = format!("SELECT {list} {from}");

            // Act
            let found = rows(&cassie, &session, &sql, params);

            // Assert
            assert_eq!(found, vec![row; 3], "{sql}");
        }
    }
}

#[test]
fn should_keep_aggregates_mixed_with_constants_on_the_typed_join_path() {
    // Arrange
    let (cassie, session) = fixture();
    let all_sql = format!("SELECT COUNT(*), 1, lower('A') {FOUR}");
    let none_sql = format!("SELECT COUNT(*), 1, lower('A') {FOUR} WHERE a1.k = 7");
    let sum_sql = format!("SELECT COALESCE(SUM(a1.k), 0) {TWO}");

    // Act
    let (matched, matched_joins) = answer(&cassie, &session, &all_sql);
    let (unmatched, unmatched_joins) = answer(&cassie, &session, &none_sql);
    let (summed, summed_joins) = answer(&cassie, &session, &sum_sql);

    // Assert
    let a = Value::String("a".to_owned());
    assert_eq!(matched, [vec![Value::Int64(3), Value::Int64(1), a.clone()]]);
    assert_eq!(unmatched, [vec![Value::Int64(0), Value::Int64(1), a]]);
    assert_eq!(summed, [vec![Value::Int64(3)]]);
    assert_eq!((matched_joins, unmatched_joins, summed_joins), (0, 0, 0));
}

#[test]
fn should_treat_a_constant_join_select_with_having_as_one_group() {
    // Arrange
    let (cassie, session) = fixture();
    let kept = format!("SELECT 1 {TWO} HAVING COUNT(*) > 0");
    let dropped = format!("SELECT 1 {TWO} HAVING COUNT(*) > 5");

    // Act
    let kept = rows(&cassie, &session, &kept, vec![]);
    let dropped = rows(&cassie, &session, &dropped, vec![]);

    // Assert
    assert_eq!(kept, [vec![Value::Int64(1)]]);
    assert_eq!(dropped, Vec::<Vec<Value>>::new());
}

#[test]
fn should_return_each_match_of_a_windowed_count_over_a_join() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = format!("SELECT COUNT(*) OVER () {TWO}");

    // Act
    let found = rows(&cassie, &session, &sql, vec![]);

    // Assert
    assert_eq!(found, vec![vec![Value::Int64(3)]; 3]);
}
