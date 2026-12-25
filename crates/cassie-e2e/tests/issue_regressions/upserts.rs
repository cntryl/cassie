//! Open issues about upserts: each test shows the right answers.

use crate::support_sql_script::{on, sql, Database};

/// Refs #2092.
#[test]
fn should_refuse_to_commit_an_upsert_whose_subquery_lost_a_column_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, code INT, a INT, b INT)",
        "CREATE UNIQUE INDEX t_c ON t (code)",
        "CREATE TABLE src (k INT, x INT, y INT)",
        "INSERT INTO src VALUES (1, 10, 20)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql(
            "INSERT INTO t VALUES (1, 7, 5, 5) ON CONFLICT (code) DO UPDATE SET (a, b) = \
             (SELECT x, y FROM src WHERE k = 1)",
        )
        .completes("INSERT 0 1"),
        on("b", "INSERT INTO t VALUES (2, 7, 0, 0)").completes("INSERT 0 1"),
        sql("ALTER TABLE src RENAME COLUMN x TO z").completes("ALTER TABLE"),
        sql("ALTER TABLE src RENAME COLUMN y TO x").completes("ALTER TABLE"),
        sql("COMMIT").fails("40001"),
        sql("SELECT * FROM t").returns(&["2|7|0|0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2424.
#[test]
fn should_calculate_with_excluded_values_of_a_numeric_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ac (id INT PRIMARY KEY, n NUMERIC, i INT, m NUMERIC(10,2))",
        "INSERT INTO ac VALUES (1, 10, 10, 10), (2, 10, 10, 10), (3, 10, 10, 10), (4, 10, 10, \
         10), (5, 10, 10, 10)",
    ]);
    let script = [
        sql(
            "INSERT INTO ac (id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = \
             excluded.n * 2 RETURNING n",
        )
        .returns(&["5.0"]),
        sql(
            "INSERT INTO ac (id, n) VALUES (2, 2.5) ON CONFLICT (id) DO UPDATE SET n = ac.n + \
             excluded.n * 2 RETURNING n",
        )
        .returns(&["15.0"]),
        sql(
            "INSERT INTO ac (id, n) VALUES (3, 2.5) ON CONFLICT (id) DO UPDATE SET n = \
             round(excluded.n) RETURNING n",
        )
        .returns(&["3"]),
        sql(
            "INSERT INTO ac (id, m) VALUES (4, 2.5) ON CONFLICT (id) DO UPDATE SET m = \
             excluded.m * 2 RETURNING m",
        )
        .returns(&["5.00"]),
        sql(
            "INSERT INTO ac (id, n) VALUES (5, 2.5) ON CONFLICT (id) DO UPDATE SET n = 1 WHERE \
             excluded.n * 2 > 1 RETURNING n",
        )
        .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2441.
#[test]
fn should_calculate_with_old_or_new_values_in_returning_of_an_upsert() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (id INT PRIMARY KEY, c INT)",
        "INSERT INTO e VALUES (1, 5)",
    ]);
    let script = [
        sql(
            "INSERT INTO e VALUES (1, 6) ON CONFLICT (id) DO UPDATE SET c = excluded.c \
             RETURNING WITH (OLD AS o, NEW AS n) o.c + 1, n.c - o.c",
        )
        .returns(&["6|1"]),
        sql(
            "INSERT INTO e VALUES (2, 6) ON CONFLICT (id) DO UPDATE SET c = excluded.c \
             RETURNING WITH (OLD AS o, NEW AS n) o.c + 1, n.c + 1",
        )
        .returns(&["NULL|7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2449.
#[test]
fn should_store_the_label_of_an_excluded_enum_value() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TYPE mood AS ENUM ('sad', 'ok')",
        "CREATE TABLE e (id INT PRIMARY KEY, one mood, t TEXT, j JSONB)",
        "INSERT INTO e (id, one) VALUES (1, 'sad')",
    ]);
    let script = [
        sql(
            "INSERT INTO e (id, one) VALUES (1, 'ok') ON CONFLICT (id) DO UPDATE SET t = \
             (SELECT excluded.one::text)",
        )
        .completes("INSERT 0 1"),
        sql("SELECT t FROM e").returns(&["ok"]),
        sql(
            "INSERT INTO e (id, one) VALUES (1, 'ok') ON CONFLICT (id) DO UPDATE SET j = \
             (SELECT to_jsonb(excluded.one))",
        )
        .completes("INSERT 0 1"),
        sql("SELECT j FROM e").returns(&[r#""ok""#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2545.
#[test]
fn should_evaluate_a_jsonb_condition_on_an_excluded_value() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, jb JSONB, a INET, c INT)",
        "INSERT INTO t VALUES (1, '2', '10.1.1.1', 5)",
    ]);
    let script = [
        sql(
            "INSERT INTO t(id, jb) VALUES (1, '3') ON CONFLICT (id) DO UPDATE SET c = 6 WHERE \
             excluded.jb > '1'",
        )
        .completes("INSERT 0 1"),
        sql("SELECT c FROM t").returns(&["6"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2545.
#[test]
fn should_evaluate_an_inet_condition_on_an_excluded_value() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, jb JSONB, a INET, c INT)",
        "INSERT INTO t VALUES (1, '2', '10.1.1.1', 5)",
    ]);
    let script = [
        sql(
            "INSERT INTO t(id, a) VALUES (1, '10.2.2.2') ON CONFLICT (id) DO UPDATE SET c = 7 \
             WHERE excluded.a << '10.0.0.0/8'",
        )
        .completes("INSERT 0 1"),
        sql("SELECT c FROM t").returns(&["7"]),
        sql(
            "INSERT INTO t(id, a) VALUES (1, '192.0.2.2') ON CONFLICT (id) DO UPDATE SET c = 8 \
             WHERE excluded.a << '10.0.0.0/8'",
        )
        .completes("INSERT 0 0"),
        sql("SELECT c FROM t").returns(&["7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
