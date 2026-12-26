//! Work of a window function whose frame grows with each row.

use crate::support_sql_fixture::sql_fixture;
use cassie::types::Value;

const ROWS: i64 = 20;

/// Refs #2582. `nextval` counts how often the statement computes an expression.
#[test]
fn should_compute_the_sort_key_of_a_running_total_once_for_each_row() {
    // Arrange
    let statements = [
        "SELECT sum(n) OVER (ORDER BY id + 0 * nextval('calls')) FROM t",
        "SELECT count(*) OVER (ORDER BY id + 0 * nextval('calls')) FROM t",
        "SELECT sum(nextval('calls')) OVER (ORDER BY id) FROM t",
    ];

    // Act
    let calls = statements.map(|sql| {
        let fixture = sql_fixture(
            "running-total",
            &[
                "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
                &format!("INSERT INTO t SELECT x, x FROM generate_series(1, {ROWS}) s(x)"),
                "CREATE SEQUENCE calls",
            ],
        );
        let rows = fixture.rows(sql).len();
        (rows, fixture.rows("SELECT currval('calls')"))
    });

    // Assert
    for (sql, calls) in statements.iter().zip(calls) {
        assert_eq!(calls, (20, vec![vec![Value::Int64(ROWS)]]), "{sql}");
    }
}

/// Runs each statement over `ROWS` rows. Returns the number of its rows and how
/// often it called the sequence.
fn counted_calls<const N: usize>(statements: [&str; N]) -> [(usize, Vec<Vec<Value>>); N] {
    statements.map(|sql| {
        let fixture = sql_fixture(
            "window-work",
            &[
                "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
                &format!("INSERT INTO t SELECT x, x FROM generate_series(1, {ROWS}) s(x)"),
                "CREATE SEQUENCE calls",
            ],
        );
        let rows = fixture.rows(sql).len();
        (rows, fixture.rows("SELECT currval('calls')"))
    })
}

/// Refs #2582. A filter and a sliding frame do not repeat work for earlier rows.
#[test]
fn should_evaluate_filters_as_well_as_sliding_sort_keys_once_for_each_row() {
    // Arrange
    let statements = [
        "SELECT count(*) FILTER (WHERE nextval('calls') > 0) OVER (ORDER BY id) FROM t",
        "SELECT bool_and(nextval('calls') > 0) OVER (ORDER BY id) FROM t",
        "SELECT sum(n) OVER (ORDER BY id + 0 * nextval('calls') \
         ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t",
    ];

    // Act
    let calls = counted_calls(statements);

    // Assert
    for (sql, calls) in statements.iter().zip(calls) {
        assert_eq!(calls, (20, vec![vec![Value::Int64(ROWS)]]), "{sql}");
    }
}

/// Refs #2374. A window without `ORDER BY` reads each row of its partition once,
/// not once for every row of the partition.
#[test]
fn should_compute_a_window_without_order_by_once_for_each_partition() {
    // Arrange
    let statements = [
        "SELECT sum(nextval('calls')) OVER () FROM t",
        "SELECT count(*) FILTER (WHERE nextval('calls') > 0) OVER () FROM t",
        "SELECT sum(nextval('calls')) OVER (PARTITION BY n % 2) FROM t",
    ];

    // Act
    let calls = counted_calls(statements);

    // Assert
    for (sql, calls) in statements.iter().zip(calls) {
        assert_eq!(calls, (20, vec![vec![Value::Int64(ROWS)]]), "{sql}");
    }
}
