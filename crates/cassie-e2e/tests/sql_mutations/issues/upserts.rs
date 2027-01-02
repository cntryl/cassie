//! Open issues about upserts: each test shows the right answers.

use crate::support_sql_script::{on, sql, Database, Step};

/// Runs an upsert that is bound again at COMMIT, then `renames` of columns that
/// its subquery reads. The transaction may fail at COMMIT, store the values of
/// the query as it was written, or refuse the rename. Returns every answer of
/// each way if none of them fits, and an empty text otherwise.
fn upsert_across_a_rename(renames: &[&str]) -> String {
    let setup = [
        "CREATE TABLE t (id INT PRIMARY KEY, code INT, a INT, b INT)",
        "CREATE UNIQUE INDEX t_c ON t (code)",
        "CREATE TABLE src (k INT, x INT, y INT)",
        "INSERT INTO src VALUES (1, 10, 20)",
    ];
    let upsert = || {
        vec![
            sql("BEGIN").completes("BEGIN"),
            sql(
                "INSERT INTO t VALUES (1, 7, 5, 5) ON CONFLICT (code) DO UPDATE SET (a, b) = \
                 (SELECT x, y FROM src WHERE k = 1)",
            )
            .completes("INSERT 0 1"),
            on("b", "INSERT INTO t VALUES (2, 7, 0, 0)").completes("INSERT 0 1"),
        ]
    };
    let after_renames = |end: [Step; 2]| {
        let mut script = upsert();
        script.extend(
            renames
                .iter()
                .map(|rename| sql(rename).completes("ALTER TABLE")),
        );
        script.extend(end);
        script
    };
    let refused_rename = {
        let mut script = upsert();
        script.extend([
            sql(renames[0]).fails("0A000"),
            sql("ROLLBACK").completes("ROLLBACK"),
            sql("SELECT * FROM t").returns(&["2|7|0|0"]),
        ]);
        script
    };
    let ways = [
        after_renames([
            sql("COMMIT").fails("40001"),
            sql("SELECT * FROM t").returns(&["2|7|0|0"]),
        ]),
        after_renames([
            sql("COMMIT").completes("COMMIT"),
            sql("SELECT * FROM t").returns(&["2|7|10|20"]),
        ]),
        refused_rename,
    ];
    let mut reports = String::new();
    for way in ways {
        let report = Database::with(&setup).differences(&way);
        if report.is_empty() {
            return report;
        }
        reports.push_str(&report);
    }
    reports
}

/// Refs #2092.
#[test]
fn should_not_lose_a_column_name_inside_the_subquery_of_a_pending_upsert() {
    // Arrange
    let renames = ["ALTER TABLE src RENAME COLUMN x TO z"];

    // Act
    let differences = upsert_across_a_rename(&renames);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2092.
#[test]
fn should_not_read_another_column_that_took_a_name_of_a_pending_upsert() {
    // Arrange
    let renames = [
        "ALTER TABLE src RENAME COLUMN x TO z",
        "ALTER TABLE src RENAME COLUMN y TO x",
    ];

    // Act
    let differences = upsert_across_a_rename(&renames);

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

/// Refs #2441.
#[test]
fn should_calculate_with_old_as_well_as_new_values_of_inserts_parameters_as_well_as_with_queries() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (id INT PRIMARY KEY, c INT)",
        "INSERT INTO e VALUES (1, 5), (2, 5)",
    ]);
    let script = [
        sql("INSERT INTO e VALUES (3, 5) RETURNING WITH (OLD AS o, NEW AS n) o.c + 1, n.c + 1")
            .returns(&["NULL|6"]),
        sql(
            "INSERT INTO e VALUES ($1, $2) ON CONFLICT (id) DO UPDATE SET c = excluded.c \
             RETURNING WITH (OLD AS o, NEW AS n) o.c + $3, n.c - o.c",
        )
        .bind(&["1", "8", "10"])
        .returns(&["15|3"]),
        sql(
            "WITH r AS (INSERT INTO e VALUES (2, 8) ON CONFLICT (id) DO UPDATE SET c = \
             excluded.c RETURNING WITH (OLD AS o, NEW AS n) n.c - o.c AS d) SELECT d * 2 FROM r",
        )
        .returns(&["6"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2449.
#[test]
fn should_read_excluded_enum_arrays_as_well_as_domains_as_their_labels() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TYPE mood AS ENUM ('sad', 'ok')",
        "CREATE TABLE e (id INT PRIMARY KEY, one mood, many mood[], t TEXT, j JSONB)",
        "INSERT INTO e (id) VALUES (1)",
    ]);
    let script = [
        sql(
            "INSERT INTO e (id, many) VALUES (1, '{ok,sad}') ON CONFLICT (id) DO UPDATE SET t = \
             (SELECT excluded.many::text) RETURNING t",
        )
        .returns(&["{ok,sad}"]),
        sql(
            "INSERT INTO e (id, many) VALUES (1, '{ok,sad}') ON CONFLICT (id) DO UPDATE SET j = \
             (SELECT to_jsonb(excluded.many)) RETURNING j",
        )
        .returns(&[r#"["ok", "sad"]"#]),
        sql(
            "INSERT INTO e (id, one) VALUES (1, 'ok') ON CONFLICT (id) DO UPDATE SET t = \
             (SELECT pg_typeof(excluded.one)::text) RETURNING t",
        )
        .returns(&["mood"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2449.
#[test]
fn should_write_an_array_of_the_outer_row_as_text_in_a_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TYPE mood AS ENUM ('sad', 'ok')",
        "CREATE TABLE a (id INT PRIMARY KEY, many mood[], n INT[], t TEXT)",
        "INSERT INTO a VALUES (1, '{ok,sad}', '{1,2}')",
    ]);
    let script = [
        sql("SELECT (SELECT a.many::text), (SELECT a.n::text) FROM a").returns(&["{ok,sad}|{1,2}"]),
        sql("UPDATE a SET t = (SELECT a.n::text) RETURNING t").returns(&["{1,2}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2449.
#[test]
fn should_read_an_excluded_domain_over_an_enum_as_its_label() {
    // Arrange
    let mut database = Database::with(&["CREATE TYPE mood AS ENUM ('sad', 'ok')"]);
    let script = [
        sql("CREATE DOMAIN feeling AS mood").completes("CREATE DOMAIN"),
        sql("CREATE TABLE e (id INT PRIMARY KEY, f feeling, t TEXT, j JSONB)")
            .completes("CREATE TABLE"),
        sql("INSERT INTO e (id) VALUES (1)").completes("INSERT 0 1"),
        sql(
            "INSERT INTO e (id, f) VALUES (1, 'ok') ON CONFLICT (id) DO UPDATE SET t = (SELECT \
             excluded.f::text), j = (SELECT to_jsonb(excluded.f)) RETURNING t, j",
        )
        .returns(&[r#"ok|"ok""#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2545. The proposed row holds `3` and `10.2.2.2`, the stored one `2`
/// and `10.1.1.1`.
#[test]
fn should_evaluate_every_jsonb_as_well_as_inet_comparison_in_an_upsert_condition() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, jb JSONB, a INET)",
        "INSERT INTO t VALUES (1, '2', '10.1.1.1')",
    ]);
    let conditions = [
        ("excluded.jb > '1'", true),
        ("excluded.jb >= '3'", true),
        ("excluded.jb < '5'", true),
        ("excluded.jb <= '2'", false),
        ("excluded.jb = '3'", true),
        ("excluded.jb <> '3'", false),
        ("excluded.jb @> '3'", true),
        ("excluded.jb <@ '3'", true),
        ("t.jb > '1'", true),
        ("t.jb < '2'", false),
        ("t.jb = '2'", true),
        ("t.jb @> '2'", true),
        ("excluded.a << '10.0.0.0/8'", true),
        ("excluded.a <<= '10.0.0.0/8'", true),
        ("excluded.a >> '10.0.0.0/8'", false),
        ("excluded.a >>= '10.1.1.1'", false),
        ("excluded.a && '10.0.0.0/8'", true),
        ("excluded.a = '10.2.2.2'", true),
        ("excluded.a <> '10.2.2.2'", false),
        ("excluded.a < '10.2.2.2'", false),
        ("excluded.a > '1.1.1.1'", true),
        ("excluded.a <= '10.2.2.2'", true),
        ("excluded.a >= '10.2.2.2'", true),
        ("t.a << '10.0.0.0/8'", true),
        ("t.a = '10.2.2.2'", false),
    ];
    let script = conditions.map(|(condition, holds)| {
        sql(&format!(
            "INSERT INTO t VALUES (1, '3', '10.2.2.2') ON CONFLICT (id) DO UPDATE SET jb = \
             t.jb WHERE {condition}"
        ))
        .completes(if holds { "INSERT 0 1" } else { "INSERT 0 0" })
    });

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2866.
#[test]
fn should_check_the_proposed_row_for_every_form_of_do_nothing() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, e INT UNIQUE, n INT NOT NULL CHECK (n > 0))",
        "INSERT INTO t VALUES (1, 1, 5)",
    ]);
    let targets = ["", "(id)", "(e)", "ON CONSTRAINT t_pkey"];
    let mut script = Vec::new();
    for target in targets {
        for (row, answer) in [
            ("(1, 1, NULL)", "23502"),
            ("(1, 1, -1)", "23514"),
            ("(1, 1, 6)", "INSERT 0 0"),
        ] {
            let insert = sql(&format!(
                "INSERT INTO t VALUES {row} ON CONFLICT {target} DO NOTHING"
            ));
            script.push(if answer.starts_with("INSERT") {
                insert.completes(answer)
            } else {
                insert.fails(answer)
            });
        }
    }
    script.push(sql("SELECT * FROM t").returns(&["1|1|5"]));

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
