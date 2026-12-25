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
