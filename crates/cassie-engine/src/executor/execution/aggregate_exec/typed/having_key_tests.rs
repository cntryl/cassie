//! HAVING reads every group key, whatever the select list shows.
use crate::app::{Cassie, CassieSession};
use crate::types::Value;

fn fixture() -> (Cassie, CassieSession) {
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE orders (id INT PRIMARY KEY, region TEXT, bucket INT)",
        "INSERT INTO orders VALUES (1, 'eu', 1), (2, 'us', 2), (3, NULL, NULL), (4, 'eu', 1)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    (cassie, session)
}

/// The grouped answer and the same query's answer from the row path.
fn both(cassie: &Cassie, session: &CassieSession, sql: &str) -> [Vec<Vec<Value>>; 2] {
    [sql.to_owned(), format!("{sql} LIMIT 100")].map(|sql| {
        cassie
            .execute_sql(session, &sql, vec![])
            .expect("query")
            .rows()
            .to_vec()
    })
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

/// Each case's answers, grouped and by rows, beside the one expected row.
fn observe(cases: &[(&'static str, Vec<Value>)]) -> Vec<(&'static str, [Vec<Vec<Value>>; 2])> {
    let (cassie, session) = fixture();
    cases
        .iter()
        .map(|(sql, _)| (*sql, both(&cassie, &session, sql)))
        .collect()
}

fn expected(cases: &[(&'static str, Vec<Value>)]) -> Vec<(&'static str, [Vec<Vec<Value>>; 2])> {
    cases
        .iter()
        .map(|(sql, row)| (*sql, [vec![row.clone()], vec![row.clone()]]))
        .collect()
}

#[test]
fn should_apply_having_to_a_group_key_left_out_of_the_select_list() {
    // Arrange
    let cases = [
        (
            "SELECT COUNT(*) FROM orders GROUP BY region HAVING region = 'eu'",
            vec![Value::Int64(2)],
        ),
        (
            "SELECT COUNT(*) FROM orders GROUP BY region HAVING region IS NULL",
            vec![Value::Int64(1)],
        ),
        (
            "SELECT COUNT(*) FROM orders GROUP BY bucket HAVING bucket = 2",
            vec![Value::Int64(1)],
        ),
        (
            "SELECT COUNT(*) FROM orders GROUP BY region, bucket \
             HAVING region = 'eu' AND bucket = 1",
            vec![Value::Int64(2)],
        ),
        (
            "SELECT bucket, COUNT(*) FROM orders GROUP BY region, bucket HAVING region = 'us'",
            vec![Value::Int64(2), Value::Int64(1)],
        ),
    ];

    // Act
    let found = observe(&cases);

    // Assert
    assert_eq!(found, expected(&cases));
}

#[test]
fn should_apply_having_to_a_renamed_group_key() {
    // Arrange
    let cases = [
        (
            "SELECT region AS r, COUNT(*) FROM orders GROUP BY region HAVING region = 'eu'",
            vec![text("eu"), Value::Int64(2)],
        ),
        (
            "SELECT bucket AS b, COUNT(*) FROM orders GROUP BY bucket HAVING bucket = 2",
            vec![Value::Int64(2), Value::Int64(1)],
        ),
    ];

    // Act
    let found = observe(&cases);

    // Assert
    assert_eq!(found, expected(&cases));
}

#[test]
fn should_read_the_group_key_in_having_when_an_output_takes_its_name() {
    // Arrange
    let cases = [
        (
            "SELECT COUNT(*) AS region FROM orders GROUP BY region HAVING region = 'us'",
            vec![Value::Int64(1)],
        ),
        (
            "SELECT bucket AS region, COUNT(*) FROM orders GROUP BY region, bucket \
             HAVING region = 'eu'",
            vec![Value::Int64(1), Value::Int64(2)],
        ),
    ];

    // Act
    let found = observe(&cases);

    // Assert
    assert_eq!(found, expected(&cases));
}
