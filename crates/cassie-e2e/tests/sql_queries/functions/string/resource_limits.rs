use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use cassie_runtime::CassieError;

use crate::support_sql_fixture::{sql_fixture_with_config, SqlFixture};

fn current_accounted_memory_bytes(fixture: &SqlFixture) -> u64 {
    fixture.cassie.metrics()["query"]["current_accounted_memory_bytes"]
        .as_u64()
        .expect("current accounted query memory")
}

#[test]
fn should_release_query_memory_after_repeat_output_is_rejected() {
    // Arrange
    let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
    config.limits.query_memory_budget_bytes = 4096;
    let fixture = sql_fixture_with_config("issue-1034-repeat-budget", &[], config);
    let memory_before = current_accounted_memory_bytes(&fixture);

    // Act
    let result = fixture.execute("SELECT repeat('x', 4096)");
    let memory_after = current_accounted_memory_bytes(&fixture);
    let follow_up = fixture.execute("SELECT 45::BIGINT");

    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    assert_eq!(memory_after, memory_before);
    assert_eq!(
        follow_up
            .expect("query after rejected repeat expansion")
            .rows(),
        &[vec![Value::Int64(45)]]
    );
}

#[test]
fn should_release_query_memory_after_padding_output_is_rejected() {
    // Arrange
    let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
    config.limits.query_memory_budget_bytes = 4096;
    let fixture = sql_fixture_with_config("issue-1034-padding-budget", &[], config);
    let memory_before = current_accounted_memory_bytes(&fixture);

    // Act
    let result = fixture.execute("SELECT lpad('x', 4096, '🙂')");
    let memory_after = current_accounted_memory_bytes(&fixture);
    let follow_up = fixture.execute("SELECT 45::BIGINT");

    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    assert_eq!(memory_after, memory_before);
    assert_eq!(
        follow_up
            .expect("query after rejected padding expansion")
            .rows(),
        &[vec![Value::Int64(45)]]
    );
}

/// Runs each statement under `budget` bytes. All of them must be refused, give
/// their memory back and leave a session that works.
fn assert_refused(label: &str, budget: usize, setup: &[&str], statements: &[&str]) {
    let mut config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    config.limits.query_memory_budget_bytes = budget;
    let fixture = sql_fixture_with_config(label, setup, config);
    for sql in statements {
        let memory_before = current_accounted_memory_bytes(&fixture);
        let result = fixture.execute(sql);
        let memory_after = current_accounted_memory_bytes(&fixture);
        let follow_up = fixture.rows("SELECT 45::BIGINT");

        let error = result.expect_err(sql);
        assert_eq!(error.sql_state(), "54000", "{sql}: {error}");
        // A session keeps what its last plan took until the next statement.
        assert!(memory_after <= memory_before, "{sql}: {memory_after}");
        assert_eq!(follow_up, vec![vec![Value::Int64(45)]], "{sql}");
    }
}

/// Refs #2848
#[test]
fn should_charge_array_fill_over_row_values_to_the_query_budget() {
    // Arrange
    let setup = [
        "CREATE TABLE shapes (id BIGINT PRIMARY KEY, n INTEGER, kept INTEGER[])",
        "INSERT INTO shapes VALUES (1, 200000, NULL)",
    ];

    // Act
    let statements = [
        "SELECT array_length(array_fill(7, ARRAY[n]), 1) FROM shapes",
        "SELECT id FROM shapes WHERE array_length(array_fill(7, ARRAY[n]), 1) > 0",
        "SELECT id FROM shapes ORDER BY array_length(array_fill(7, ARRAY[n]), 1)",
        "UPDATE shapes SET kept = array_fill(7, ARRAY[n])",
        "UPDATE shapes SET n = array_length(array_fill(7, ARRAY[n]), 1)",
    ];

    // Assert
    assert_refused("array-fill-budget", 1024 * 1024, &setup, &statements);
}

/// Refs #2848
#[test]
fn should_charge_text_arguments_and_concat_output_to_the_query_budget() {
    // Arrange
    let setup = [
        "CREATE TABLE sizes (id BIGINT PRIMARY KEY, c TEXT, n INTEGER)",
        "INSERT INTO sizes VALUES (1, 'x', 300000)",
    ];

    // Act
    let statements = [
        // Four arguments of 300 kB do not fit together.
        "SELECT length(concat(repeat(c, n), repeat(c, n), repeat(c, n), repeat(c, n))) FROM sizes",
        "SELECT id FROM sizes WHERE length(concat(repeat(c, n), repeat(c, n), repeat(c, n), \
         repeat(c, n))) > 0",
        // Two arguments fit, but not beside the text made of them.
        "SELECT length(concat(repeat(c, n), repeat(c, n))) FROM sizes",
    ];

    // Assert
    assert_refused("concat-budget", 1024 * 1024, &setup, &statements);
}

/// Refs #2848. What one term of a filter built is given back before the next.
#[test]
fn should_give_back_the_arguments_of_a_finished_call() {
    // Arrange
    let mut config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    config.limits.query_memory_budget_bytes = 1024 * 1024;
    let fixture = sql_fixture_with_config(
        "released-arguments",
        &[
            "CREATE TABLE sizes (id BIGINT PRIMARY KEY, c TEXT, n INTEGER)",
            "INSERT INTO sizes VALUES (1, 'x', 300000)",
        ],
        config,
    );

    // Act
    let rows = fixture.rows(
        "SELECT length(repeat(c, n)) + length(repeat(c, n)) + length(repeat(c, n)) \
         + length(repeat(c, n)) FROM sizes \
         WHERE repeat(c, n) <> 'a' AND repeat(c, n) <> 'b' AND repeat(c, n) <> 'c' \
         AND repeat(c, n) <> 'd'",
    );

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(1_200_000)]]);
}

/// Refs #2849
#[test]
fn should_refuse_array_to_string_and_array_replace_over_the_query_budget() {
    // Arrange
    let setup = [
        "CREATE TABLE lists (id BIGINT PRIMARY KEY, n INTEGER, c TEXT, wide INTEGER)",
        "INSERT INTO lists VALUES (1, 1000, 'x', 100000)",
    ];

    // Act
    let statements = [
        "SELECT length(array_to_string(array_fill(1, ARRAY[1000]), repeat('x', 100000)))",
        "SELECT array_length(array_replace(array_fill('a'::text, ARRAY[1000]), 'a', \
         repeat('x', 100000)), 1)",
        "SELECT length(array_to_string(array_fill(1, ARRAY[n]), repeat(c, wide))) FROM lists",
        "SELECT id FROM lists WHERE array_length(array_replace(array_fill('a'::text, ARRAY[n]), \
         'a', repeat(c, wide)), 1) > 0",
    ];

    // Assert
    assert_refused("array-text-budget", 4 * 1024 * 1024, &setup, &statements);
}

/// Refs #2850
#[test]
fn should_refuse_a_reg_cast_of_a_constant_over_the_query_budget() {
    // Arrange
    let setup = ["CREATE TABLE shapes (id BIGINT PRIMARY KEY)"];

    // Act
    let statements = [
        "SELECT repeat('x', 10000000)::regclass",
        "SELECT repeat('x', 10000000)::regtype",
        "SELECT id FROM shapes WHERE id = repeat('x', 10000000)::regclass::bigint",
    ];

    // Assert
    assert_refused("reg-cast-budget", 1024 * 1024, &setup, &statements);
}

/// Refs #2850
#[test]
fn should_cast_a_table_name_to_regclass() {
    // Arrange
    let fixture = crate::support_sql_fixture::sql_fixture(
        "reg-cast-name",
        &["CREATE TABLE shapes (id BIGINT PRIMARY KEY)"],
    );

    // Act
    let rows = fixture.rows("SELECT 'shapes'::regclass::text, 'integer'::regtype::text");

    // Assert
    assert_eq!(
        rows,
        vec![vec![
            Value::String("shapes".into()),
            Value::String("integer".into())
        ]]
    );
}
