//! `DROP COLUMN` in a transaction discards the column's value in staged rows.
use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn run(fixture: &SqlFixture, statements: &[&str]) {
    for sql in statements {
        let _ = fixture.rows(sql);
    }
}

fn table(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE sd (id INT, c TEXT)",
            "INSERT INTO sd VALUES (1, 'stored')",
        ],
    )
}

fn rows(fixture: &SqlFixture) -> Vec<Vec<Value>> {
    fixture.rows("SELECT id, c FROM sd ORDER BY id")
}

fn expected(value: &Value) -> Vec<Vec<Value>> {
    vec![
        vec![Value::Int64(1), value.clone()],
        vec![Value::Int64(2), value.clone()],
    ]
}

#[test]
fn should_give_staged_rows_the_default_of_a_column_added_again() {
    for operations in [
        &[
            "ALTER TABLE sd DROP COLUMN c",
            "ALTER TABLE sd ADD COLUMN c TEXT DEFAULT 'new'",
        ][..],
        &["ALTER TABLE sd DROP COLUMN c, ADD COLUMN c TEXT DEFAULT 'new'"][..],
    ] {
        // Arrange
        let fixture = table("staged-drop-default");
        run(
            &fixture,
            &[
                "BEGIN",
                "UPDATE sd SET c = 'updated' WHERE id = 1",
                "INSERT INTO sd VALUES (2, 'inserted')",
            ],
        );

        // Act
        run(&fixture, operations);
        let inside = rows(&fixture);
        run(&fixture, &["COMMIT"]);

        // Assert
        let new = expected(&Value::String("new".to_string()));
        assert_eq!(inside, new, "{operations:?}");
        assert_eq!(rows(&fixture), new, "{operations:?}");
    }
}

#[test]
fn should_give_staged_rows_null_in_a_column_added_again_with_another_type() {
    // Arrange
    let fixture = table("staged-drop-null");
    run(
        &fixture,
        &[
            "BEGIN",
            "UPDATE sd SET c = 'updated' WHERE id = 1",
            "INSERT INTO sd VALUES (2, 'inserted')",
        ],
    );

    // Act
    run(
        &fixture,
        &[
            "ALTER TABLE sd DROP COLUMN c",
            "ALTER TABLE sd ADD COLUMN c INTEGER",
        ],
    );
    let inside = rows(&fixture);
    run(&fixture, &["COMMIT"]);

    // Assert
    assert_eq!(inside, expected(&Value::Null));
    assert_eq!(rows(&fixture), expected(&Value::Null));
}

#[test]
fn should_restore_staged_values_on_rollback_to_a_savepoint_before_the_drop() {
    // Arrange
    let fixture = table("staged-drop-savepoint");
    run(
        &fixture,
        &[
            "BEGIN",
            "UPDATE sd SET c = 'updated' WHERE id = 1",
            "INSERT INTO sd VALUES (2, 'inserted')",
            "SAVEPOINT before_drop",
            "ALTER TABLE sd DROP COLUMN c",
        ],
    );

    // Act
    run(&fixture, &["ROLLBACK TO SAVEPOINT before_drop", "COMMIT"]);

    // Assert
    assert_eq!(
        rows(&fixture),
        vec![
            vec![Value::Int64(1), Value::String("updated".to_string())],
            vec![Value::Int64(2), Value::String("inserted".to_string())],
        ]
    );
}
