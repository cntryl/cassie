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

/// Refs #2415.
#[test]
fn should_fix_the_columns_of_views_over_derived_tables_or_with_queries() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (x INT, y TEXT)",
        "CREATE TABLE b (k INT, v INT)",
        "INSERT INTO a VALUES (1, 'a')",
        "INSERT INTO b VALUES (1, 100)",
        "CREATE VIEW derived AS SELECT * FROM (SELECT * FROM a) s JOIN b ON s.x = b.k",
        "CREATE VIEW named AS WITH c AS (SELECT * FROM a) SELECT * FROM c JOIN b ON c.x = b.k",
        "CREATE VIEW either AS SELECT * FROM a UNION ALL SELECT k, 'k' FROM b",
        "CREATE VIEW first AS SELECT DISTINCT ON (x) * FROM a ORDER BY x",
        "ALTER TABLE a ADD COLUMN z INT DEFAULT 3",
        "ALTER TABLE b ADD COLUMN w INT DEFAULT 9",
    ]);
    let script = [
        sql("SELECT * FROM derived").returns(&["1|a|1|100"]),
        sql("SELECT * FROM named").returns(&["1|a|1|100"]),
        sql("SELECT * FROM either ORDER BY y").returns(&["1|a", "1|k"]),
        sql("SELECT * FROM first").returns(&["1|a"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2415.
#[test]
fn should_fix_the_columns_of_views_over_a_using_join() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (x INT, id INT, \"User Name\" TEXT)",
        "CREATE TABLE b (id INT, v INT)",
        "CREATE TABLE c (v INT, id INT, x INT)",
        "INSERT INTO a VALUES (1, 7, 'u')",
        "INSERT INTO b VALUES (7, 100)",
        "INSERT INTO c VALUES (100, 7, 5)",
        "CREATE VIEW inner_join AS SELECT * FROM a JOIN b USING (id)",
        "CREATE VIEW left_join AS SELECT * FROM b \"B 1\" LEFT JOIN a \"A\" USING (id)",
        "CREATE VIEW two_keys AS SELECT * FROM b JOIN c USING (v, id)",
        "CREATE VIEW one_side AS SELECT b.* FROM a JOIN b USING (id)",
        "ALTER TABLE a ADD COLUMN z INT DEFAULT 3",
        "ALTER TABLE b ADD COLUMN w INT DEFAULT 9",
    ]);
    let script = [
        sql("SELECT * FROM inner_join").returns(&["7|1|u|100"]),
        sql("SELECT * FROM left_join").returns(&["7|100|1|u"]),
        sql("SELECT * FROM two_keys").returns(&["100|7|5"]),
        sql("SELECT * FROM one_side").returns(&["7|100"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
