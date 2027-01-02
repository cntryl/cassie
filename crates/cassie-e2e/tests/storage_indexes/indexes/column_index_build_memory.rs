//! Work that reads every row stays within the query memory budget.

use cassie::types::Value;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;

use crate::support_sql_fixture::{sql_fixture_with_config, SqlFixture};

const BUDGET: usize = 2 * 1_024 * 1_024;

/// A table of 8 MB, four times the budget.
fn wide_table(label: &str, options: &str) -> SqlFixture {
    let mut config = cassie::config::CassieRuntimeConfig::from_env().expect("runtime config");
    config.limits.query_memory_budget_bytes = BUDGET;
    let fixture = sql_fixture_with_config(
        label,
        &[&format!(
            "CREATE TABLE wide (id INT PRIMARY KEY, v INT, body TEXT) {options}"
        )],
        config,
    );
    for start in (1..=512).step_by(16) {
        let end = start + 15;
        fixture
            .execute(&format!(
                "INSERT INTO wide SELECT i, i, repeat('x', 16384) \
                 FROM generate_series({start}, {end}) AS g(i)"
            ))
            .expect("insert wide rows");
    }
    fixture
}

/// The rows of a statement and the peak of the memory it was charged for.
fn measured(fixture: &SqlFixture, sql: &str) -> Result<(Vec<Vec<Value>>, usize), CassieError> {
    fixture.cassie.execute_sql_with_cancellation_converted(
        &fixture.session,
        sql,
        vec![],
        &QueryCancellationHandle::new(),
        |result, controls| Ok((result.rows().to_vec(), controls.peak_query_memory_bytes())),
    )
}

fn has_index(fixture: &SqlFixture) -> bool {
    fixture
        .cassie
        .midge
        .list_indexes()
        .expect("list indexes")
        .iter()
        .any(|index| index.name.contains("wide_v"))
}

/// Refs #2808.
#[test]
fn should_keep_a_column_index_build_within_the_query_memory_budget() {
    // Arrange
    let fixture = wide_table("column-index-build-memory", "");

    // Act
    // One segment holds the whole table here, and 16 rows below.
    let refused = fixture.error("CREATE INDEX wide_v ON wide USING column (v)");
    let listed = has_index(&fixture);
    let (_, peak) = measured(
        &fixture,
        "CREATE INDEX wide_v ON wide USING column (v) WITH (segment_size = 16)",
    )
    .expect("one segment fits the budget");

    // Assert
    assert_eq!(refused.sql_state(), "54000", "{refused}");
    assert!(!listed);
    assert!(has_index(&fixture));
    assert!((16 * 16_384..=BUDGET).contains(&peak), "peak of {peak}");
    assert_eq!(
        fixture.rows("SELECT SUM(v) FROM wide"),
        [[Value::Int64(512 * 513 / 2)]]
    );
}

/// Refs #2808.
#[test]
fn should_verify_a_projection_within_the_query_memory_budget() {
    // Arrange
    let fixtures = ["", "WITH (storage = column_store)"]
        .map(|options| wide_table("projection-verification-memory", options));

    // Act
    let checks = fixtures.each_ref().map(|fixture| {
        measured(fixture, "VERIFY PROJECTION wide MODE full")
            .expect("one row at a time fits the budget")
    });

    // Assert
    for (rows, peak) in checks {
        assert_eq!(rows[0][0], Value::String("verified".to_owned()));
        assert!((16_384..=BUDGET).contains(&peak), "peak of {peak}");
    }
}
