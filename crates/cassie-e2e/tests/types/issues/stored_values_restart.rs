//! Values that have to be the same after a restart on local storage.

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;

fn open(path: &str) -> Cassie {
    let config = crate::support_sql::with_test_root_password(
        CassieRuntimeConfig::from_env().expect("runtime config"),
    );
    let cassie = Cassie::new_with_data_dir_and_config(path, config).expect("open local Cassie");
    cassie.startup().expect("start local Cassie");
    cassie
}

fn run(cassie: &Cassie, sql: &str) -> Result<Vec<Vec<Value>>, String> {
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(&session, sql, vec![])
        .map(|result| result.rows().to_vec())
        .map_err(|error| format!("{sql}: {}", error.sql_state()))
}

fn run_in_two_instances(
    path: &str,
    setup: &[&str],
    after: &[&str],
    query: &str,
) -> Result<Vec<Vec<Value>>, String> {
    let first = open(path);
    for sql in setup {
        run(&first, sql)?;
    }
    drop(first);
    let second = open(path);
    for sql in after {
        run(&second, sql)?;
    }
    run(&second, query)
}

/// Runs `setup` in one instance and `after` and `query` in the next one on the
/// same directory. A statement that fails is returned with its SQLSTATE.
fn across_a_restart(
    label: &str,
    setup: &[&str],
    after: &[&str],
    query: &str,
) -> Result<Vec<Vec<Value>>, String> {
    crate::support_sql::use_local_storage();
    let path = crate::support_sql::data_dir(label);
    let outcome = run_in_two_instances(&path, setup, after, query);
    let _ = std::fs::remove_dir_all(&path);
    outcome
}

/// Refs #2404.
#[test]
fn should_keep_every_digit_of_a_numeric_default_after_a_restart() {
    // Arrange
    let setup = ["CREATE TABLE nd (id INT, a NUMERIC DEFAULT 12345678901234567890.123)"];
    let after = ["INSERT INTO nd (id) VALUES (1)"];

    // Act
    let stored = across_a_restart(
        "numeric-default-restart",
        &setup,
        &after,
        "SELECT CAST(a AS TEXT) FROM nd",
    );

    // Assert
    let exact = Value::String("12345678901234567890.123".to_owned());
    assert_eq!(stored, Ok(vec![vec![exact]]));
}

/// Refs #2609.
#[test]
fn should_keep_special_double_precision_values_after_a_restart() {
    // Arrange
    let setup = [
        "CREATE TABLE f (i INT PRIMARY KEY, x DOUBLE PRECISION)",
        "INSERT INTO f VALUES (1, 'NaN'), (2, 'Infinity'), (3, '-Infinity')",
    ];

    // Act
    let stored = across_a_restart(
        "special-float-restart",
        &setup,
        &[],
        "SELECT CAST(x AS TEXT) FROM f ORDER BY i",
    );

    // Assert
    let text = |value: &str| vec![Value::String(value.to_owned())];
    assert_eq!(
        stored,
        Ok(vec![text("NaN"), text("Infinity"), text("-Infinity")])
    );
}

/// Refs #2357. The accepted spellings of the refused statements.
#[test]
fn should_open_stored_views_and_functions_over_ambiguous_names_after_a_restart() {
    // Arrange
    let setup = [
        "CREATE TABLE u (id INT PRIMARY KEY, n INT)",
        "INSERT INTO u VALUES (1, 10), (2, 5)",
        "CREATE VIEW named AS SELECT n AS id, u.id AS k FROM u ORDER BY u.id",
        "CREATE VIEW unioned AS SELECT id AS a FROM u UNION SELECT n FROM u ORDER BY a",
        "CREATE FUNCTION add_n(n INT) RETURNS INT AS 'n + 1'",
    ];

    // Act
    let stored = across_a_restart(
        "ambiguous-names-restart",
        &setup,
        &["INSERT INTO u VALUES (3, 7)"],
        "SELECT (SELECT sum(id) FROM named)::int, (SELECT count(*) FROM unioned)::int, add_n(9)",
    );

    // Assert
    assert_eq!(
        stored,
        Ok(vec![vec![
            Value::Int64(22),
            Value::Int64(6),
            Value::Int64(10)
        ]])
    );
}
