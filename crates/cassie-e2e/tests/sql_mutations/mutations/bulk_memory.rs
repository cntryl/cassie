//! Bulk TRUNCATE memory boundary (#1605).

use cassie_test_support::support_sql_fixture::sql_fixture_with_config;

#[test]
fn should_truncate_a_large_table_without_materializing_row_ids() {
    // Arrange
    let mut config = cassie::config::CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = 8 * 1024 * 1024;
    let fixture = sql_fixture_with_config("bulk_truncate_memory", &[], config);
    fixture
        .execute("CREATE TABLE bulk_truncate (id INT PRIMARY KEY, payload TEXT)")
        .unwrap();
    for start in (1..=20_000).step_by(500) {
        let values = (start..=start + 499)
            .map(|id| format!("({id}, 'payload-{id}')"))
            .collect::<Vec<_>>()
            .join(",");
        fixture
            .execute(&format!(
                "INSERT INTO bulk_truncate (id, payload) VALUES {values}"
            ))
            .unwrap();
    }

    // Act
    let result = fixture.execute("TRUNCATE TABLE bulk_truncate");

    // Assert
    assert!(result.is_ok(), "TRUNCATE retained row-ID state: {result:?}");
    assert_eq!(
        fixture.rows("SELECT COUNT(*) FROM bulk_truncate"),
        vec![vec![cassie::types::Value::Int64(0)]]
    );
}
