//! A bare source table name in a joined `RETURNING` stands for that table's row.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

fn fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE n (id INT PRIMARY KEY, r INT)",
            "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
            "INSERT INTO n VALUES (1, 0)",
            "INSERT INTO t VALUES (1, 3)",
        ],
    )
}

/// The single composite cell of a one-row, one-column result, as text.
fn only_row_text(rows: &[Vec<Value>]) -> String {
    let [row] = rows else {
        panic!("expected one row, got {}", rows.len());
    };
    let [cell] = row.as_slice() else {
        panic!("expected one column, got {}", row.len());
    };
    match cell {
        Value::String(text) => text.clone(),
        Value::Typed(typed) => typed.text(),
        other => panic!("expected a composite cell, got {other:?}"),
    }
}

#[test]
fn should_return_the_whole_row_of_a_source_in_joined_dml_returning() {
    // Arrange
    let fixture = fixture("joined-whole-row-returning");

    // Act
    let updated = fixture.rows("UPDATE n SET r = 1 FROM t WHERE n.id = t.id RETURNING t");
    let deleted = fixture.rows("DELETE FROM n USING t WHERE n.id = t.id RETURNING t");

    // Assert
    assert_eq!(only_row_text(&updated), "(1,3)");
    assert_eq!(only_row_text(&deleted), "(1,3)");
}
