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
