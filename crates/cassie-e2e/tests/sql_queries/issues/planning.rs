//! Open issues about planning: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2443.
#[test]
fn should_plan_a_sum_of_many_columns_within_the_deadline() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (n INT, f FLOAT)",
        "INSERT INTO t VALUES (1, 2)",
    ]);
    let statement =
        sql("SELECT f + f + f + f + f + f + f + f + f + f + f + f + f FROM t").returns(&["26"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The time to type a chain was exponential in its length.
#[test]
fn should_plan_a_long_chain_of_operators() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [sql("SELECT DATE '2024-01-01' + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1").returns(&["2024-01-31"]), sql("SELECT 'a' || 1 || 'a' || 1 || 'a' || 1 || 'a' || 1 || 'a' || 1 || 'a' || 1 || 'a' || 1 || 'a' || 1 || 'a' || 1 || 'a' || 1 || 'a' || 1 || 'a' || 1 || 'a' || 1").returns(&["a1a1a1a1a1a1a1a1a1a1a1a1a1"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2443.
#[test]
fn should_keep_the_result_types_of_chains_with_mixed_operands() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE m (n INT, f FLOAT, d NUMERIC, dt DATE, j JSONB)",
        r#"INSERT INTO m VALUES (1, 2, 1.5, '2026-01-01', '{"a":1,"b":2}')"#,
    ]);
    let script = [
        sql("SELECT n + d + n, n + f + n, f * f * n FROM m")
            .returns(&["3.5|4|4"])
            .types(&[1700, 701, 701]),
        sql("SELECT dt + n + n, dt + interval '1 day' + interval '1 day' FROM m")
            .returns(&["2026-01-03|2026-01-03 00:00:00"])
            .types(&[1082, 1114]),
        sql("SELECT j - 'a' - 'b', j || j || j FROM m")
            .returns(&[r#"{}|{"a": 1, "b": 2}"#])
            .types(&[3802, 3802]),
        sql("SELECT dt + dt + n FROM m").fails("42883"),
        sql("SELECT n + n + true FROM m").fails("42883"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
