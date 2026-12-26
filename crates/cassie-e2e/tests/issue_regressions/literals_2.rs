//! Further open issues about literals: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2481.
#[test]
fn should_read_a_quoted_array_of_a_select_for_every_element_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ci (id INT PRIMARY KEY, ia INT[], ta TEXT[], ba BOOLEAN[], na NUMERIC[], \
         da DATE[], ua UUID[], fa FLOAT8[], tsa TIMESTAMP[])",
    ]);
    let cases = [
        ("ia", "{3,4}", "{3,4}"),
        ("ia", "{}", "{}"),
        ("ta", "{a,b}", "{a,b}"),
        ("ba", "{t,f}", "{t,f}"),
        ("na", "{1.5}", "{1.5}"),
        ("da", "{2026-01-02}", "{2026-01-02}"),
        (
            "ua",
            "{00000000-0000-0000-0000-00000000000a}",
            "{00000000-0000-0000-0000-00000000000a}",
        ),
        ("fa", "{2.5}", "{2.5}"),
        ("tsa", "{2026-01-02 03:04:05}", r#"{"2026-01-02 03:04:05"}"#),
    ];
    let mut script = Vec::new();
    for (id, (column, input, stored)) in (1..).zip(cases) {
        script.extend([
            sql(&format!(
                "INSERT INTO ci (id, {column}) SELECT {id}, '{input}'"
            ))
            .completes("INSERT 0 1"),
            sql(&format!("SELECT {column} FROM ci WHERE id = {id}")).returns(&[stored]),
        ]);
    }

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2481.
#[test]
fn should_read_quoted_literals_of_a_union_or_a_subquery_as_text() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ci (id INT PRIMARY KEY, ia INT[], ta TEXT[])",
        "INSERT INTO ci (id) VALUES (1)",
    ]);
    // PostgreSQL gives such literals the type text before the assignment.
    let script = [
        sql("INSERT INTO ci (id, ia) SELECT 3, '{1}' UNION ALL SELECT 4, '{2}'").fails("42804"),
        sql("UPDATE ci SET (ia, ta) = (SELECT '{9}', '{z}') WHERE id = 1").fails("42804"),
        sql("SELECT count(*), count(ia) FROM ci").returns(&["1|0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2517.
#[test]
fn should_read_a_quoted_literal_beside_every_other_type_of_value() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TYPE mood AS ENUM ('sad', 'ok')",
        "CREATE DOMAIN posi AS INT CHECK (VALUE > 0)",
        "CREATE TABLE t (id INT PRIMARY KEY, tm TIME, iv INTERVAL, u UUID, m mood, p posi, i INT, \
         n NUMERIC, ts TIMESTAMPTZ)",
        "INSERT INTO t (id) VALUES (1)",
    ]);
    let script = [
        sql("SELECT coalesce(tm, '10:00'), coalesce(iv, '1 day') FROM t")
            .returns(&["10:00:00|1 day"]),
        sql("SELECT coalesce(u, '00000000-0000-0000-0000-00000000000a') FROM t")
            .returns(&["00000000-0000-0000-0000-00000000000a"]),
        sql("SELECT coalesce(m, 'ok'), coalesce(p, '5') FROM t").returns(&["ok|5"]),
        sql("SELECT coalesce(i, '7'), coalesce(ts, '2026-01-02 03:00+00') FROM t")
            .returns(&["7|2026-01-02 03:00:00+00"]),
        sql("SELECT greatest(i, '7'), least(i, '7'), nullif(i, '7'), greatest(n, '2.5') FROM t")
            .returns(&["7|7|NULL|2.5"]),
        sql("SELECT * FROM (VALUES (1), ('2')) v(x) ORDER BY x").returns(&["1", "2"]),
        sql("SELECT * FROM (VALUES ('{1}'::int[]), ('{2,3}')) v(x)").returns(&["{1}", "{2,3}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2517.
#[test]
fn should_name_a_quoted_literal_that_does_not_fit_the_other_value() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, i INT)"]);
    let script = [
        "SELECT coalesce(i, 'abc') FROM t",
        "SELECT greatest(i, 'abc') FROM t",
        "SELECT CASE WHEN true THEN i ELSE 'abc' END FROM t",
    ]
    .map(|statement| {
        sql(statement)
            .fails("22P02")
            .with_error_field('M', r#"invalid input syntax for type integer: "abc""#)
    });

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2522.
#[test]
fn should_insert_a_quoted_array_of_a_select_only_where_no_row_exists() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE w (n INT, ia INT[])"]);
    let insert = "INSERT INTO w (n, ia) SELECT 1, '{1,2}' WHERE NOT EXISTS (SELECT 1 FROM w \
                  WHERE n = 1)";
    let script = [
        sql(insert).completes("INSERT 0 1"),
        sql(insert).completes("INSERT 0 0"),
        sql("INSERT INTO w (n, ia) SELECT 2, '{a}'")
            .fails("22P02")
            .with_error_field('M', r#"invalid input syntax for type integer: "a""#),
        sql("SELECT n, ia FROM w").returns(&["1|{1,2}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2541.
#[test]
fn should_read_the_escape_format_of_bytea_in_every_write() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE av (id INT PRIMARY KEY, b BYTEA)",
        "INSERT INTO av VALUES (9, 'x')",
    ]);
    let script = [
        sql(r"INSERT INTO av VALUES (1, 'a\\b\001')").completes("INSERT 0 1"),
        sql(r"UPDATE av SET b = 'x\\y\377' WHERE id = 9").completes("UPDATE 1"),
        sql("COPY av FROM STDIN")
            .copy_input("2\ta\\\\\\\\b\\\\001\n")
            .completes("COPY 1"),
        sql("SELECT id, b FROM av ORDER BY id").returns(&[
            r"1|\x615c6201",
            r"2|\x615c6201",
            r"9|\x785c79ff",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2541.
#[test]
fn should_refuse_a_malformed_escape_of_bytea_without_storing_it() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE av (id INT PRIMARY KEY, b BYTEA)",
        r"INSERT INTO av VALUES (1, '\x00')",
    ]);
    let script = [
        sql(r"INSERT INTO av VALUES (3, 'a\')").fails("22P02"),
        sql(r"INSERT INTO av VALUES (4, '\9')").fails("22P02"),
        sql(r"UPDATE av SET b = '\12' WHERE id = 1").fails("22P02"),
        sql("COPY av FROM STDIN")
            .copy_input("5\ta\\\\\n")
            .fails("22P02"),
        sql("SELECT id, b FROM av").returns(&[r"1|\x00"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2564.
#[test]
fn should_compare_power_with_a_quoted_number_through_every_operator() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT, f DOUBLE PRECISION, m NUMERIC(10,2))",
        "INSERT INTO t VALUES (1, 4, 4, 4)",
    ]);
    let mut script = Vec::new();
    for column in ["n", "f", "m"] {
        script.extend([
            sql(&format!(
                "SELECT power({column}, 2) = '16', power({column}, 2) <> '16', \
                 power({column}, 2) < '17', power({column}, 2) > '15' FROM t"
            ))
            .returns(&["t|f|t|t"]),
            sql(&format!(
                "SELECT '16' = power({column}, 2), '17' > power({column}, 2) FROM t"
            ))
            .returns(&["t|t"]),
            sql(&format!(
                "SELECT power({column}, 2) IN ('16'), power({column}, 2) NOT IN ('16'), \
                 power({column}, 2) BETWEEN '10' AND '20', CASE power({column}, 2) WHEN '16' \
                 THEN 'y' ELSE 'n' END FROM t"
            ))
            .returns(&["t|f|t|y"]),
        ]);
    }

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The table of the statements that #2604 lists.
const PLACES: [&str; 2] = [
    "CREATE TABLE q (id INT PRIMARY KEY, s SMALLINT, d DATE, ts TIMESTAMPTZ, iv INTERVAL, \
     b BOOLEAN, ia INT[], bin BYTEA)",
    r"INSERT INTO q VALUES (1, 7, '2024-01-10', '2024-01-10 10:00+00', '2 days', true, '{1,2,3}', '\x0102')",
];

/// Refs #2604.
#[test]
fn should_give_an_untyped_literal_the_type_that_its_place_needs() {
    // Arrange
    let mut database = Database::with(&PLACES);
    let script = [
        sql("SELECT ia NOT IN ('{2}') FROM q").returns(&["t"]),
        sql("SELECT iv * '2' FROM q").returns(&["4 days"]),
        sql("SELECT (d, 1) = ('2024-01-05', 1) FROM q").returns(&["f"]),
        sql("SELECT greatest(ts, '2024-01-05') FROM q").returns(&["2024-01-10 10:00:00+00"]),
        sql("SELECT lag(d, 1, '2024-01-05') OVER (ORDER BY id) FROM q").returns(&["2024-01-05"]),
        sql("SELECT bin = 'abc' FROM q").returns(&["f"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2604.
#[test]
fn should_refuse_an_untyped_literal_that_does_not_fit_its_place() {
    // Arrange
    let mut database = Database::with(&PLACES);
    let script = [
        sql("SELECT b = ANY (ARRAY['t']) FROM q").fails("42883"),
        sql("SELECT ts NOT IN ('1 day') FROM q").fails("22007"),
        sql("SELECT s < '99999' FROM q").fails("22003"),
        sql("SELECT d + '3' FROM q").fails("42725"),
        sql("UPDATE q SET d = d + '3'").fails("42725"),
        sql("UPDATE q SET b = (b = ANY (ARRAY['t']))").fails("42883"),
        sql("SELECT d, b FROM q").returns(&["2024-01-10|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2604.
#[test]
fn should_give_an_undeclared_parameter_the_type_that_its_place_needs() {
    // Arrange
    let mut database = Database::with(&PLACES);
    let script = [
        sql("SELECT s < $1 FROM q").bind(&["99999"]).fails("22003"),
        sql("SELECT iv * $1 FROM q")
            .bind(&["2"])
            .returns(&["4 days"]),
        sql("SELECT greatest(ts, $1) FROM q")
            .bind(&["2024-01-05"])
            .returns(&["2024-01-10 10:00:00+00"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
