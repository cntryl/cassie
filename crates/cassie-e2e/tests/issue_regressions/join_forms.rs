//! Open issues about join forms that are not supported yet: each test shows the
//! right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2207.
#[test]
fn should_join_naturally_on_every_column_with_the_same_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (k INT, j INT, x TEXT)",
        "CREATE TABLE b (k INT, j INT, y TEXT)",
        "CREATE TABLE z (q INT)",
        "INSERT INTO a VALUES (1, 1, 'a1'), (2, 2, 'a2'), (3, 3, 'a3')",
        "INSERT INTO b VALUES (1, 1, 'b1'), (2, 9, 'b2'), (4, 4, 'b4')",
        "INSERT INTO z VALUES (7)",
    ]);
    let script = [
        sql("SELECT * FROM a NATURAL JOIN b")
            .returns(&["1|1|a1|b1"])
            .names(&["k", "j", "x", "y"]),
        sql("SELECT * FROM a NATURAL INNER JOIN b").returns(&["1|1|a1|b1"]),
        sql("SELECT * FROM a NATURAL LEFT JOIN b ORDER BY 1, 2").returns(&[
            "1|1|a1|b1",
            "2|2|a2|NULL",
            "3|3|a3|NULL",
        ]),
        sql("SELECT * FROM a NATURAL RIGHT JOIN b ORDER BY 1, 2").returns(&[
            "1|1|a1|b1",
            "2|9|NULL|b2",
            "4|4|NULL|b4",
        ]),
        sql("SELECT * FROM a NATURAL FULL JOIN b ORDER BY 1, 2").returns(&[
            "1|1|a1|b1",
            "2|2|a2|NULL",
            "2|9|NULL|b2",
            "3|3|a3|NULL",
            "4|4|NULL|b4",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2207.
#[test]
fn should_join_naturally_without_a_common_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (k INT, j INT, x TEXT)",
        "CREATE TABLE b (k INT, j INT, y TEXT)",
        "CREATE TABLE z (q INT)",
        "INSERT INTO a VALUES (1, 1, 'a1'), (2, 2, 'a2'), (3, 3, 'a3')",
        "INSERT INTO b VALUES (1, 1, 'b1'), (2, 9, 'b2'), (4, 4, 'b4')",
        "INSERT INTO z VALUES (7)",
    ]);
    let script = [
        sql("SELECT * FROM a NATURAL JOIN z ORDER BY 1")
            .returns(&["1|1|a1|7", "2|2|a2|7", "3|3|a3|7"])
            .names(&["k", "j", "x", "q"]),
        sql("SELECT * FROM a NATURAL LEFT OUTER JOIN z ORDER BY 1")
            .returns(&["1|1|a1|7", "2|2|a2|7", "3|3|a3|7"]),
        sql("SELECT * FROM a NATURAL FULL JOIN z ORDER BY 1")
            .returns(&["1|1|a1|7", "2|2|a2|7", "3|3|a3|7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2254.
#[test]
fn should_join_right_as_well_as_full_with_using() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t1 (k INT, x INT)",
        "CREATE TABLE t2 (k BIGINT, y INT)",
        "INSERT INTO t1 VALUES (1, 10), (2, 20)",
        "INSERT INTO t2 VALUES (2, 200), (3, 300)",
    ]);
    let script = [
        sql("SELECT * FROM t1 RIGHT JOIN t2 USING (k) ORDER BY k")
            .returns(&["2|20|200", "3|NULL|300"])
            .names(&["k", "x", "y"])
            .types(&[20, 23, 23]),
        sql("SELECT * FROM t1 FULL JOIN t2 USING (k) ORDER BY k")
            .returns(&["1|10|NULL", "2|20|200", "3|NULL|300"])
            .names(&["k", "x", "y"])
            .types(&[20, 23, 23]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2254.
#[test]
fn should_name_the_result_of_a_using_join() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t1 (k INT, x INT)",
        "CREATE TABLE t2 (k BIGINT, y INT)",
        "INSERT INTO t1 VALUES (1, 10), (2, 20)",
        "INSERT INTO t2 VALUES (2, 200), (3, 300)",
    ]);
    let script = [
        sql("SELECT * FROM t1 JOIN t2 USING (k) AS u").returns(&["2|20|200"]),
        sql("SELECT u.k FROM t1 FULL JOIN t2 USING (k) AS u ORDER BY 1")
            .returns(&["1", "2", "3"])
            .types(&[20]),
        sql("SELECT u.x FROM t1 JOIN t2 USING (k) AS u").fails("42703"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2254.
#[test]
fn should_join_using_between_tables_with_column_alias_lists() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t1 (k INT, x INT)",
        "CREATE TABLE t2 (k BIGINT, y INT)",
        "INSERT INTO t1 VALUES (1, 10), (2, 20)",
        "INSERT INTO t2 VALUES (2, 200), (3, 300)",
    ]);
    let script = [
        sql("SELECT * FROM t1 AS a (p, q) JOIN t2 AS b (p, r) USING (p)")
            .returns(&["2|20|200"])
            .names(&["p", "q", "r"])
            .types(&[20, 23, 23]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
