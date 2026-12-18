//! SQL entry-point witnesses stay within the aggregate path's admitted tree.
use super::*;

#[test]
fn should_reuse_shared_supported_case_arguments_without_evaluating_unshared_arguments() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let values = typed(
        &cassie,
        &session,
        "SELECT SUM(CASE WHEN n = 2 THEN 3 ELSE 0 END), \
            COUNT(CASE WHEN n = 2 THEN 3 ELSE 0 END), \
            SUM(CASE WHEN n = 2 THEN 4 ELSE 0 END) FROM expression_rows",
    )
    .expect("supported typed CASE aggregates");

    // Assert
    assert_eq!(values, [Value::Int64(3), Value::Int64(3), Value::Int64(4)]);
}

#[test]
fn should_key_shared_case_lanes_by_source_position_across_filter_masks() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let values = typed(
        &cassie,
        &session,
        "SELECT SUM(CASE WHEN denom = 2 THEN 3 WHEN denom = 0 THEN 1 ELSE NULL END) \
            FILTER (WHERE kind = 'credit'), \
            SUM(CASE WHEN denom = 2 THEN 3 WHEN denom = 0 THEN 1 ELSE NULL END) \
            FILTER (WHERE kind = 'debit') FROM expression_rows",
    )
    .expect("each aggregate must use its own source rows");

    // Assert
    assert_eq!(values, [Value::Int64(3), Value::Int64(1)]);
}

#[test]
fn should_keep_unsupported_arithmetic_aggregate_arguments_on_sql_fallback() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = "SELECT SUM(n + 1) FROM expression_rows";

    // Act
    let declined = typed(&cassie, &session, sql).expect_err("generic arithmetic is unsupported");
    let result = cassie
        .execute_sql(&session, sql, vec![])
        .expect("scalar aggregate fallback");

    // Assert
    assert!(declined.contains("prepare_specs"), "{declined}");
    assert_eq!(result.rows(), vec![vec![Value::Int64(3)]]);
}
