//! What a query may use when nothing is configured.

use super::fixture::scalar;
use super::support_sql_fixture::sql_fixture;

#[test]
fn should_return_more_than_100_000_rows_by_default() {
    // Arrange
    let fixture = sql_fixture("default-limits-rows", &[]);

    // Act
    let rows = fixture.rows("SELECT n FROM generate_series(1, 100001) AS s(n)");

    // Assert
    assert_eq!(rows.len(), 100_001);
}

#[test]
fn should_sort_more_than_10_mib_by_default() {
    // Arrange
    let fixture = sql_fixture("default-limits-memory", &[]);

    // Act
    let bytes = scalar(
        &fixture,
        "SELECT sum(length(body))::bigint FROM \
         (SELECT repeat('x', 1048576) || n AS body FROM generate_series(1, 12) AS s(n) ORDER BY 1) AS t",
    );

    // Assert
    assert_eq!(bytes, 12 * 1_048_576 + 15);
}
