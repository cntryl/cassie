//! Open issue about `NULLIF` over more types: the answers of `PostgreSQL`.

use crate::support_sql_script::{sql, Database};

/// Refs #2372.
#[test]
fn should_return_null_from_nullif_for_equal_column_values_of_each_type() {
    // Arrange
    let mut database = Database::with(&[
        "SET TIME ZONE 'UTC'",
        "CREATE TABLE n (id INT, v VARCHAR(10), a TEXT[], z TIMESTAMPTZ, i INTERVAL, j JSONB)",
        "INSERT INTO n VALUES (1, '', '{a,b}', '2026-01-01 00:00+00', '1 day', '1'), (2, 'x', '{b,c}', '2026-01-02 00:00+00', '2 days', '2')",
    ]);
    let script = [
        sql("SELECT nullif(v, '') FROM n ORDER BY id").returns(&["NULL", "x"]),
        sql("SELECT nullif(a, '{a,b}') FROM n ORDER BY id").returns(&["NULL", "{b,c}"]),
        sql("SELECT nullif(z, '2026-01-01 00:00+00') FROM n ORDER BY id")
            .returns(&["NULL", "2026-01-02 00:00:00+00"]),
        sql("SELECT nullif(i, '1 day') FROM n ORDER BY id").returns(&["NULL", "2 days"]),
        sql("SELECT nullif(j, '1') FROM n ORDER BY id").returns(&["NULL", "2"]),
        sql("UPDATE n SET v = nullif(v, ''), a = nullif(a, '{a,b}') WHERE id = 1 RETURNING v, a")
            .returns(&["NULL|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2372.
#[test]
fn should_keep_refusing_nullif_of_json_which_has_no_equality() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE n (j JSON)", "INSERT INTO n VALUES ('{}')"]);
    let script = [
        sql("SELECT nullif(j, j) FROM n").fails("42883"),
        sql("SELECT nullif('{}'::json, '{}'::json)").fails("42883"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
