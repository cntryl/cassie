//! A list-membership WHERE keeps an aggregate on the typed path, whose memory
//! does not grow with the number of qualifying rows.

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;

const TABLE: &str = "typed_in_list_facts";
const ROWS: i64 = 4_000;
const QUERY_BUDGET_BYTES: usize = 2 * 1024 * 1024;

fn region(id: i64) -> i64 {
    id % 8
}

fn day(id: i64) -> i64 {
    id % 31
}

fn fixture() -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
    config.limits.query_memory_budget_bytes = QUERY_BUDGET_BYTES;
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            &format!(
                "CREATE TABLE {TABLE} (id INT NOT NULL, region INT NOT NULL, \
                 day INT NOT NULL, amount INT NOT NULL, label TEXT NOT NULL)"
            ),
            vec![],
        )
        .expect("create table");
    let rows = (0..ROWS)
        .map(|id| {
            (
                Some(format!("row-{id:05}")),
                serde_json::json!({
                    "id": id,
                    "region": region(id),
                    "day": day(id),
                    "amount": id,
                    "label": format!("label-{id:05}-{}", "x".repeat(200)),
                }),
            )
        })
        .collect();
    cassie
        .midge
        .put_fresh_documents(TABLE, rows)
        .expect("seed rows");
    (cassie, session)
}

fn count_and_sum(cassie: &Cassie, session: &CassieSession, filter: &str) -> Vec<Value> {
    let result = cassie
        .execute_sql(
            session,
            &format!("SELECT COUNT(*), SUM(amount) FROM {TABLE} WHERE {filter}"),
            vec![],
        )
        .unwrap_or_else(|error| panic!("{filter}: {error}"));
    result.rows()[0].clone()
}

fn expected(keep: impl Fn(i64) -> bool) -> Vec<Value> {
    let ids = (0..ROWS).filter(|id| keep(*id));
    let count = ids.clone().count();
    let sum: i64 = ids.sum();
    vec![
        Value::Int64(i64::try_from(count).expect("count")),
        Value::Int64(sum),
    ]
}

#[test]
fn should_aggregate_an_integer_list_filter_within_a_small_query_budget() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let actual = count_and_sum(&cassie, &session, "region IN (1, 2, 3, 4, 5, 6)");

    // Assert
    assert_eq!(actual, expected(|id| (1..=6).contains(&region(id))));
}

#[test]
fn should_aggregate_a_negated_list_filter_within_a_small_query_budget() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let actual = count_and_sum(&cassie, &session, "region NOT IN (0, 7)");

    // Assert
    assert_eq!(actual, expected(|id| !matches!(region(id), 0 | 7)));
}

#[test]
fn should_aggregate_a_list_filter_beside_a_between_range_within_a_small_query_budget() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let actual = count_and_sum(
        &cassie,
        &session,
        "region IN (1, 2, 3, 4, 5, 6) AND day BETWEEN 3 AND 25",
    );

    // Assert
    assert_eq!(
        actual,
        expected(|id| (1..=6).contains(&region(id)) && (3..=25).contains(&day(id)))
    );
}

#[test]
fn should_match_the_plain_evaluator_for_text_then_date_list_filters() {
    // Arrange
    let (cassie, session) = fixture();
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE typed_in_list_dates (d DATE NOT NULL, tag TEXT NOT NULL, n INT NOT NULL)",
            vec![],
        )
        .expect("create dates");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO typed_in_list_dates VALUES ('2025-01-02', 'a', 1), \
             ('2025-01-03', 'b', 2), ('2025-01-04', 'a', 4)",
            vec![],
        )
        .expect("seed dates");
    let run = |filter: &str| {
        cassie
            .execute_sql(
                &session,
                &format!("SELECT COUNT(*), SUM(n) FROM typed_in_list_dates WHERE {filter}"),
                vec![],
            )
            .unwrap_or_else(|error| panic!("{filter}: {error}"))
            .rows()[0]
            .clone()
    };

    // Act
    let by_text = run("tag IN ('a', 'zzz')");
    let by_date = run("d IN ('2025-01-02', '2025-01-04')");
    let by_date_and_text = run("d IN ('2025-01-03') AND tag IN ('b')");

    // Assert
    assert_eq!(by_text, vec![Value::Int64(2), Value::Int64(5)]);
    assert_eq!(by_date, vec![Value::Int64(2), Value::Int64(5)]);
    assert_eq!(by_date_and_text, vec![Value::Int64(1), Value::Int64(2)]);
}

#[test]
fn should_aggregate_an_arithmetic_filter_within_a_small_query_budget() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let actual = count_and_sum(&cassie, &session, "region + 0 = 3 OR day * 2 > 50");

    // Assert
    assert_eq!(actual, expected(|id| region(id) == 3 || day(id) * 2 > 50));
}

#[test]
fn should_keep_integer_division_semantics_in_arithmetic_filters() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let divided = count_and_sum(&cassie, &session, "amount / 3 > 1000");
    let remainder = count_and_sum(&cassie, &session, "amount % 7 = 0");

    // Assert
    assert_eq!(divided, expected(|id| id / 3 > 1000));
    assert_eq!(remainder, expected(|id| id % 7 == 0));
}

#[test]
fn should_report_division_by_zero_from_arithmetic_filters() {
    // Arrange
    let (cassie, session) = fixture();
    let run = |filter: &str| {
        cassie
            .execute_sql(
                &session,
                &format!("SELECT COUNT(*) FROM {TABLE} WHERE {filter}"),
                vec![],
            )
            .expect_err(filter)
            .to_string()
    };

    // Act
    let zero = run("amount / (region - region) = 1");

    // Assert
    assert!(zero.contains("division by zero"), "{zero}");
}
