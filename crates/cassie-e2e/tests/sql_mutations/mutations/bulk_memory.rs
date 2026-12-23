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

/// Statements may use 16 MiB here, and each result below is over 100 kB.
fn budgeted(label: &str, setup: &[&str]) -> cassie_test_support::support_sql_fixture::SqlFixture {
    let mut config = cassie::config::CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = 16 * 1024 * 1024;
    let mut statements = vec![
        "CREATE TABLE wide (id BIGINT PRIMARY KEY, n BIGINT, t TEXT)",
        "INSERT INTO wide SELECT i, 0, 'x' FROM generate_series(1, 1000) AS g(i)",
        "CREATE SEQUENCE built",
    ];
    statements.extend(setup);
    sql_fixture_with_config(label, &statements, config)
}

/// Runs a statement the budget refuses, and counts the rows it built first.
/// A sequence keeps its value when the statement that advanced it fails.
fn rows_built_before_refusal(
    fixture: &cassie_test_support::support_sql_fixture::SqlFixture,
    statement: &str,
) -> i64 {
    let refused = fixture.execute(statement).expect_err("over the budget");
    assert!(
        refused.to_string().contains("query memory budget exceeded"),
        "{refused}"
    );
    match &fixture.rows("SELECT nextval('built')")[0][0] {
        cassie::types::Value::Int64(next) => next - 1,
        other => panic!("sequence value {other:?}"),
    }
}

#[test]
fn should_stop_an_update_when_its_new_rows_outgrow_the_budget() {
    // Arrange
    let fixture = budgeted("update_prepared_memory", &[]);

    // Act
    let built = rows_built_before_refusal(
        &fixture,
        "UPDATE wide SET t = repeat('x', 100000), n = nextval('built')",
    );

    // Assert
    assert!(built < 200, "{built} rows of 100 kB were built");
}

#[test]
fn should_stop_an_update_when_its_returned_rows_outgrow_the_budget() {
    // Arrange
    let fixture = budgeted("update_returning_memory", &[]);

    // Act
    let built = rows_built_before_refusal(
        &fixture,
        "UPDATE wide SET n = 1 RETURNING repeat(t, 100000), nextval('built')",
    );

    // Assert
    assert!(built < 200, "{built} rows of 100 kB were built");
}

#[test]
fn should_stop_an_insert_when_its_returned_rows_outgrow_the_budget() {
    // Arrange
    let fixture = budgeted("insert_returning_memory", &[]);

    // Act
    let built = rows_built_before_refusal(
        &fixture,
        "INSERT INTO wide SELECT i, 0, 'x' FROM generate_series(1001, 2000) AS g(i) \
         RETURNING repeat(t, 100000), nextval('built')",
    );

    // Assert
    assert!(built < 200, "{built} rows of 100 kB were built");
}

#[test]
fn should_stop_a_projection_when_large_results_follow_small_ones() {
    // Arrange
    let fixture = budgeted("projection_growth_memory", &[]);

    // Act
    let built = rows_built_before_refusal(
        &fixture,
        "SELECT CASE WHEN id <= 191 THEN t ELSE repeat(t, 4000000) END, nextval('built') \
         FROM wide ORDER BY id",
    );

    // Assert
    assert!(built < 200, "{} rows of 4 MB were built", built - 191);
}

#[test]
fn should_stop_an_array_aggregate_when_its_elements_outgrow_the_budget() {
    // Arrange
    let fixture = budgeted("array_aggregate_memory", &[]);

    // Act
    let built = rows_built_before_refusal(
        &fixture,
        "SELECT array_agg(string_to_array(repeat(',', 9999), ',')) \
         FILTER (WHERE nextval('built') > 0) FROM wide",
    );

    // Assert
    assert!(
        built < 40,
        "{built} arrays of 10,000 elements were collected"
    );
}

#[test]
fn should_store_an_array_that_the_budget_can_hold() {
    // Arrange
    let fixture = budgeted("stored_array_memory", &["CREATE TABLE lists (v BIGINT[])"]);

    // Act
    let stored = fixture
        .execute("INSERT INTO lists SELECT array_agg(i) FROM generate_series(1, 5000) AS g(i)");

    // Assert
    assert!(stored.is_ok(), "{stored:?}");
    assert_eq!(
        fixture.rows("SELECT cardinality(v) FROM lists"),
        vec![vec![cassie::types::Value::Int64(5000)]]
    );
}

#[test]
fn should_build_a_jsonb_object_that_the_budget_can_hold() {
    // Arrange
    let fixture = budgeted("jsonb_object_memory", &[]);

    // Act
    let rows = fixture.rows(
        "SELECT length(jsonb_object_agg(i, 'x')::text) FROM generate_series(1, 8000) AS g(i)",
    );

    // Assert
    assert_eq!(rows, vec![vec![cassie::types::Value::Int64(102_893)]]);
}
