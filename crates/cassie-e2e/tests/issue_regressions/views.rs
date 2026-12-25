//! Open issues about views: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2147.
#[test]
fn should_keep_the_column_names_of_a_view_in_its_whole_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "INSERT INTO src VALUES (1, 100)",
        "CREATE VIEW vw AS SELECT id, v FROM src",
    ]);
    let statement = sql("SELECT to_jsonb(x) FROM vw x(a, b)").returns(&[r#"{"v": 100, "id": 1}"#]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2415.
#[test]
fn should_fix_the_columns_of_a_view_over_star() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT, y TEXT)",
        "CREATE VIEW v AS SELECT * FROM g",
        "ALTER TABLE g ADD COLUMN z INT",
        "INSERT INTO g VALUES (1, 'a', 3)",
    ]);
    let script = [
        sql("SELECT count(*) FROM information_schema.columns WHERE table_name = 'v'")
            .returns(&["2"]),
        sql("SELECT * FROM v").returns(&["1|a"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
