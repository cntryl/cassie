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
    let script = [
        sql("SELECT to_jsonb(x) FROM vw x(a, b)").returns(&[r#"{"v": 100, "id": 1}"#]),
        sql("SELECT row_to_json(x) FROM vw x(a, b)").returns(&[r#"{"id":1,"v":100}"#]),
        sql("SELECT to_jsonb(x) FROM src x(a, b)").returns(&[r#"{"v": 100, "id": 1}"#]),
        sql("SELECT to_jsonb(x) FROM (SELECT id, v FROM src) x(a, b)")
            .returns(&[r#"{"a": 1, "b": 100}"#]),
        sql("SELECT a, b FROM vw x(a, b)").returns(&["1|100"]),
    ];

    // Act
    let differences = database.differences(&script);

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

/// Refs #2415. Expected rows are `PostgreSQL` 19's.
#[test]
fn should_fix_the_columns_of_views_over_a_qualified_star_or_a_join() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT, y TEXT)",
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "INSERT INTO src VALUES (1, 100)",
        "CREATE VIEW qualified AS SELECT t.* FROM g t",
        "CREATE VIEW joined AS SELECT * FROM g JOIN src ON src.id = g.x",
        "ALTER TABLE g ADD COLUMN z INT",
        "ALTER TABLE src ADD COLUMN extra INT",
        "INSERT INTO g VALUES (1, 'a', 3)",
    ]);
    let script = [
        sql("SELECT * FROM qualified")
            .names(&["x", "y"])
            .returns(&["1|a"]),
        sql("SELECT * FROM joined")
            .names(&["x", "y", "id", "v"])
            .returns(&["1|a|1|100"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2415.
#[test]
fn should_keep_the_old_name_of_a_renamed_column_in_a_view_over_star() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT, y TEXT)",
        "INSERT INTO g VALUES (1, 'a')",
        "CREATE VIEW v AS SELECT * FROM g",
        "ALTER TABLE g RENAME COLUMN y TO renamed",
    ]);
    let statement = sql("SELECT * FROM v").names(&["x", "y"]).returns(&["1|a"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
