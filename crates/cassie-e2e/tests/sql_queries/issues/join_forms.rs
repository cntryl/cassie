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

/// Refs #2207, #2254.
#[test]
fn should_read_the_merged_columns_of_joined_joins() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (k INT, x INT)",
        "CREATE TABLE b (k BIGINT, y INT)",
        "CREATE TABLE c (k INT, z INT)",
        "INSERT INTO a VALUES (1, 10), (2, 20)",
        "INSERT INTO b VALUES (2, 200), (3, 300)",
        "INSERT INTO c VALUES (3, 3000), (1, 1000)",
        "CREATE VIEW v AS SELECT * FROM a NATURAL FULL JOIN b",
    ]);
    let script = [
        sql("SELECT * FROM a FULL JOIN b USING (k) FULL JOIN c USING (k) ORDER BY k").returns(&[
            "1|10|NULL|1000",
            "2|20|200|NULL",
            "3|NULL|300|3000",
        ]),
        sql("SELECT k, count(*) FROM a FULL JOIN b USING (k) WHERE k > 1 GROUP BY k ORDER BY k")
            .returns(&["2|1", "3|1"]),
        sql("SELECT u.*, w.k FROM a JOIN b USING (k) AS u LEFT JOIN c USING (k) AS w")
            .returns(&["2|2"]),
        sql("SELECT * FROM v ORDER BY k").returns(&["1|10|NULL", "2|20|200", "3|NULL|300"]),
        sql("SELECT * FROM a JOIN c ON a.k = c.k NATURAL JOIN b").fails("42702"),
        sql("SELECT x FROM a JOIN b USING (k) AS a").fails("42712"),
        sql("SELECT x FROM a l JOIN b USING (k) AS l").fails("42712"),
        sql("SELECT x FROM a JOIN b USING (k) u").fails("42601"),
        sql("SELECT * FROM a FULL JOIN b USING (k) ORDER BY 1 DESC").returns(&[
            "3|NULL|300",
            "2|20|200",
            "1|10|NULL",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
