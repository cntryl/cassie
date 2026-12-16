//! Integer filters and aggregates over typed lanes answer exactly as the
//! per-row evaluator does, across lane chunks, NULLs, and integer overflow.
use crate::app::{Cassie, CassieSession};
use crate::types::Value;

/// 3,000 rows: `a` cycles 0..10, `x` is NULL on every seventh row and `id`
/// otherwise, `big` is near `i64::MAX` on every row.
fn facts() -> (Cassie, CassieSession) {
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE facts (id INTEGER PRIMARY KEY, a INTEGER NOT NULL, \
                x INTEGER, big BIGINT NOT NULL)",
            vec![],
        )
        .expect("table");
    for first in (1..=3_000).step_by(500) {
        let rows = (first..first + 500)
            .map(|id| {
                let x = if id % 7 == 0 {
                    "NULL".to_owned()
                } else {
                    id.to_string()
                };
                format!("({id}, {}, {x}, {})", id % 10, i64::MAX - 1)
            })
            .collect::<Vec<_>>()
            .join(", ");
        cassie
            .execute_sql(
                &session,
                &format!("INSERT INTO facts VALUES {rows}"),
                vec![],
            )
            .expect("rows");
    }
    (cassie, session)
}

fn row(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Value> {
    let result = cassie.execute_sql(session, sql, vec![]).expect("query");
    let rows = result.rows();
    assert_eq!(rows.len(), 1, "{sql}");
    rows[0].clone()
}

/// The fixture rows whose `a` satisfies `keep`, as `(id, x)`.
fn kept(keep: impl Fn(i64) -> bool) -> Vec<(i64, Option<i64>)> {
    (1..=3_000_i64)
        .filter(|id| keep(id % 10))
        .map(|id| (id, (id % 7 != 0).then_some(id)))
        .collect()
}

fn expected(rows: &[(i64, Option<i64>)]) -> Vec<Value> {
    let values = rows.iter().filter_map(|(_, x)| *x).collect::<Vec<_>>();
    let count_star = i64::try_from(rows.len()).expect("count");
    let count_x = i64::try_from(values.len()).expect("count");
    let sum = values.iter().sum::<i64>();
    vec![
        Value::Int64(count_star),
        Value::Int64(count_x),
        if values.is_empty() {
            Value::Null
        } else {
            Value::Int64(sum)
        },
    ]
}

const TOTALS: &str = "SELECT COUNT(*), COUNT(x), SUM(x) FROM facts WHERE ";

#[test]
fn should_total_the_rows_a_range_filter_keeps_across_lane_chunks() {
    // Arrange
    let (cassie, session) = facts();

    // Act
    let totals = row(&cassie, &session, &format!("{TOTALS}a BETWEEN 2 AND 5"));

    // Assert
    assert_eq!(totals, expected(&kept(|a| (2..=5).contains(&a))));
}

#[test]
fn should_total_the_rows_an_or_filter_keeps() {
    // Arrange
    let (cassie, session) = facts();

    // Act
    let totals = row(&cassie, &session, &format!("{TOTALS}a = 1 OR a >= 8"));

    // Assert
    assert_eq!(totals, expected(&kept(|a| a == 1 || a >= 8)));
}

#[test]
fn should_total_nothing_when_the_filter_keeps_no_row() {
    // Arrange
    let (cassie, session) = facts();

    // Act
    let totals = row(&cassie, &session, &format!("{TOTALS}a > 100"));

    // Assert
    assert_eq!(totals, [Value::Int64(0), Value::Int64(0), Value::Null]);
}

#[test]
fn should_average_the_non_null_values_a_filter_keeps() {
    // Arrange
    let (cassie, session) = facts();
    let values = kept(|a| a < 3)
        .into_iter()
        .filter_map(|(_, x)| x)
        .collect::<Vec<_>>();
    let sum = i32::try_from(values.iter().sum::<i64>()).expect("small sum");
    let count = u32::try_from(values.len()).expect("small count");
    let mean = f64::from(sum) / f64::from(count);

    // Act
    let average = row(&cassie, &session, "SELECT AVG(x) FROM facts WHERE a < 3");

    // Assert
    // Result rows carry a numeric aggregate as its text.
    let Value::String(average) = &average[0] else {
        panic!("AVG(integer) is numeric text: {average:?}");
    };
    let average = average.parse::<f64>().expect("numeric text");
    assert!((average - mean).abs() < 1e-9, "{average} != {mean}");
}

#[test]
fn should_sum_integers_past_the_bigint_range_as_numeric() {
    // Arrange
    let (cassie, session) = facts();
    let rows = i128::try_from(kept(|a| a == 4).len()).expect("count");
    let total = rows * i128::from(i64::MAX - 1);

    // Act
    let sum = row(&cassie, &session, "SELECT SUM(big) FROM facts WHERE a = 4");

    // Assert
    assert_eq!(sum, [Value::String(total.to_string())]);
}
