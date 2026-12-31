//! The values of a `SUM` that a rollup answers for its table.

use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::types::Value;

const ROLLUP: &str = "CREATE ROLLUP daily ON sales USING time_bucket('1 day', at) GROUP BY g \
     AGGREGATES SUM(amount) AS total";
const QUERY: &str =
    "SELECT g, SUM(amount) AS total FROM sales GROUP BY time_bucket('1 day', at), g";

/// Runs `statements`, and then the query as the rollup and as the table answers
/// it, with the number of answers that came from the rollup.
fn answers(statements: &[&str]) -> ([Vec<Vec<Value>>; 2], u64) {
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("tester", None);
    let run = |sql: &str| {
        let result = cassie.execute_sql(&session, sql, vec![]);
        result
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .rows()
            .to_vec()
    };
    for sql in statements {
        run(sql);
    }
    let rewrites = || {
        let hits = &cassie.metrics()["rollups"]["rewrite_hits"];
        hits.as_u64().expect("rewrite counter")
    };
    let before = rewrites();
    let rollup = run(&format!("{QUERY} ORDER BY total"));
    // A rollup never answers a query with HAVING.
    let table = run(&format!("{QUERY} HAVING COUNT(*) > 0 ORDER BY total"));
    ([rollup, table], rewrites() - before)
}

/// Refs #2750.
#[test]
fn should_answer_a_bigint_sum_from_a_rollup_with_the_values_of_the_table() {
    // Arrange
    let rows = |largest: &str| {
        format!(
            "INSERT INTO sales VALUES (1, '2026-01-01', 'a', 9), (2, '2026-01-01', 'b', 5), \
             (3, '2026-01-01', 'b', 5), (4, '2026-01-01', 'c', NULL), \
             (5, '2026-01-01', 'd', {largest}), (6, '2026-01-01', 'd', {largest})"
        )
    };
    let table = |data_type: &str| {
        format!("CREATE TABLE sales (id INT PRIMARY KEY, at TIMESTAMP, g TEXT, amount {data_type})")
    };
    let (small, large) = (rows("100"), rows("9223372036854775807"));
    let change = "ALTER TABLE sales ALTER COLUMN amount TYPE BIGINT";
    let (int, bigint, numeric) = (table("INT"), table("BIGINT"), table("NUMERIC"));

    // Act
    let answers = [
        vec![int.as_str(), &small, ROLLUP, change, "REFRESH ROLLUP daily"],
        vec![bigint.as_str(), &small, ROLLUP],
        vec![bigint.as_str(), &large, ROLLUP],
        vec![numeric.as_str(), &small, ROLLUP],
    ]
    .map(|statements| answers(&statements));

    // Assert
    for (case, ([rollup, table], rewrites)) in answers.iter().enumerate() {
        assert_eq!(rollup, table, "case {case}");
        assert_eq!(*rewrites, 1, "case {case}: answers from the rollup");
    }
    assert_eq!(answers[0].0[0][0][1], Value::Int64(9));
}
