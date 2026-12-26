//! Open issues about alter type: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2176.
#[test]
fn should_change_a_column_to_a_domain_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE DOMAIN dt AS TEXT CHECK (VALUE <> 'bad')",
        "CREATE TABLE c (x TEXT)",
        "CREATE TABLE d (x TEXT)",
        "INSERT INTO d VALUES ('bad')",
    ]);
    let script = [
        sql("ALTER TABLE c ALTER COLUMN x TYPE dt").completes("ALTER TABLE"),
        sql("INSERT INTO c VALUES ('bad')").fails("23514"),
        sql("ALTER TABLE d ALTER COLUMN x TYPE dt").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2411.
#[test]
fn should_refuse_an_unknown_column_in_using_of_a_type_change() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, c INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql("ALTER TABLE t ALTER COLUMN c TYPE TEXT USING nosuch::text").fails("42703"),
        sql("ALTER TABLE t ALTER COLUMN c TYPE TEXT USING t.nosuch::text").fails("42703"),
        sql("ALTER TABLE t ALTER COLUMN c TYPE BIGINT USING other.c").fails("42P01"),
        sql("SELECT id, c FROM t ORDER BY id").returns(&["1|10", "2|20"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2412.
#[test]
fn should_round_a_default_when_a_column_becomes_an_integer() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE f (id INT, c DOUBLE PRECISION DEFAULT 2.5)",
        "ALTER TABLE f ALTER COLUMN c TYPE INT",
        "INSERT INTO f (id) VALUES (2)",
    ]);
    let statement = sql("SELECT c FROM f").returns(&["3"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2412.
#[test]
fn should_keep_the_padding_of_a_quoted_char_array_column() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE p ("Num" CHAR(4)[])"#,
        "INSERT INTO p VALUES ('{ab,c}')",
    ]);
    let statement = sql(r#"SELECT "Num", octet_length("Num"::text) FROM p"#)
        .returns(&[r#"{"ab  ","c   "}|15"#]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2412.
#[test]
fn should_convert_the_column_that_a_type_change_names() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE q ("Num" INT, """Num""" INT)"#,
        "INSERT INTO q VALUES (1, 2)",
    ]);
    let script = [
        sql(r#"ALTER TABLE q ALTER COLUMN "Num" TYPE TEXT USING "Num"::text"#)
            .completes("ALTER TABLE"),
        sql(r#"SELECT "Num", """Num""" FROM q"#).returns(&["1|2"]),
        sql(r#"ALTER TABLE q ALTER COLUMN """Num""" TYPE TEXT USING """Num"""::text"#)
            .completes("ALTER TABLE"),
        sql(r#"SELECT "Num", """Num""" FROM q"#).returns(&["1|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2412.
#[test]
fn should_resolve_each_quoted_using_input_by_its_declared_column() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE q ("Num" INT, """Num""" CHAR(3)[], result TEXT)"#,
        "INSERT INTO q VALUES (7, '{a}', 'old')",
    ]);
    let script = [
        sql(r#"ALTER TABLE q ALTER COLUMN result TYPE TEXT
               USING "Num"::text || ':' || octet_length(q."""Num"""[1])::text"#)
        .completes("ALTER TABLE"),
        sql(r#"SELECT "Num", result FROM q"#).returns(&["7|7:3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2457.
#[test]
fn should_give_each_using_the_values_from_before_the_statement() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (c TEXT, d TEXT)",
        "INSERT INTO t VALUES ('c1', 'd1')",
    ]);
    let script = [
        sql(
            "ALTER TABLE t ALTER COLUMN d TYPE TEXT USING c::text, ALTER COLUMN c TYPE TEXT \
             USING d::text",
        )
        .completes("ALTER TABLE"),
        sql("SELECT c, d FROM t").returns(&["d1|c1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2615.
#[test]
fn should_accept_a_shorter_varchar_when_only_the_default_is_too_long() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE v1 (id INT PRIMARY KEY, c TEXT DEFAULT 'abcdef')",
        "INSERT INTO v1 VALUES (1, 'x')",
    ]);
    let script = [
        sql("ALTER TABLE v1 ALTER COLUMN c TYPE VARCHAR(3)").completes("ALTER TABLE"),
        sql("INSERT INTO v1 (id) VALUES (2)").fails("22001"),
        sql("SELECT id, c FROM v1").returns(&["1|x"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2615.
#[test]
fn should_keep_the_default_as_written_through_type_changes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE d1 (id INT PRIMARY KEY, c NUMERIC DEFAULT 3.14159)",
        "CREATE TABLE d2 (id INT PRIMARY KEY, c NUMERIC(6,2) DEFAULT 3.14159)",
    ]);
    let script = [
        sql("ALTER TABLE d1 ALTER COLUMN c TYPE INT").completes("ALTER TABLE"),
        sql("ALTER TABLE d1 ALTER COLUMN c TYPE TEXT").completes("ALTER TABLE"),
        sql("INSERT INTO d1 (id) VALUES (1) RETURNING c").returns(&["3.14159"]),
        sql("ALTER TABLE d2 ALTER COLUMN c TYPE NUMERIC").completes("ALTER TABLE"),
        sql("INSERT INTO d2 (id) VALUES (1) RETURNING c").returns(&["3.14159"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2615.
#[test]
fn should_keep_the_time_of_a_default_through_a_change_to_date() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE d3 (id INT PRIMARY KEY, c TIMESTAMP DEFAULT '2024-01-02 03:04:05')",
    ]);
    let script = [
        sql("ALTER TABLE d3 ALTER COLUMN c TYPE DATE").completes("ALTER TABLE"),
        sql("ALTER TABLE d3 ALTER COLUMN c TYPE TIMESTAMP").completes("ALTER TABLE"),
        sql("INSERT INTO d3 (id) VALUES (1) RETURNING c").returns(&["2024-01-02 03:04:05"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2457.
#[test]
fn should_validate_not_null_against_the_final_type_rewrite_atomically() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE nn_rewrite (id INT PRIMARY KEY, v INT)",
        "INSERT INTO nn_rewrite VALUES (1, NULL)",
    ]);
    let script = [
        sql(
            "ALTER TABLE nn_rewrite ALTER COLUMN v SET NOT NULL, ALTER COLUMN v TYPE TEXT \
             USING v::text",
        )
        .fails("23502"),
        sql("INSERT INTO nn_rewrite VALUES (2, NULL)").completes("INSERT 0 1"),
        sql("SELECT id, v, pg_typeof(v) FROM nn_rewrite ORDER BY id")
            .returns(&["1|NULL|integer", "2|NULL|integer"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2457.
#[test]
fn should_preflight_the_complete_alter_statement_before_rewrite() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE atomic_alter (id INT PRIMARY KEY, v INT)",
        "INSERT INTO atomic_alter VALUES (1, 7)",
    ]);
    let script = [
        sql(
            "ALTER TABLE atomic_alter ALTER COLUMN v TYPE TEXT USING v::text, \
             ADD CONSTRAINT v_prefix CHECK (v LIKE 'x%')",
        )
        .fails("23514"),
        sql("SELECT v, pg_typeof(v) FROM atomic_alter").returns(&["7|integer"]),
        sql("SELECT count(*) FROM pg_constraint \
             WHERE conrelid = 'atomic_alter'::regclass AND conname = 'v_prefix'")
        .returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2615.
#[test]
fn should_convert_a_default_literal_without_rewriting_a_sequence_default() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE converted_default (id INT PRIMARY KEY, n DOUBLE PRECISION DEFAULT 2.5)",
        "CREATE TABLE serial_default (id SERIAL PRIMARY KEY)",
    ]);
    let script = [
        sql("ALTER TABLE converted_default ALTER COLUMN n TYPE INT").completes("ALTER TABLE"),
        sql("INSERT INTO converted_default (id) VALUES (1) RETURNING n").returns(&["3"]),
        sql("ALTER TABLE serial_default ALTER COLUMN id TYPE BIGINT").completes("ALTER TABLE"),
        sql("INSERT INTO serial_default DEFAULT VALUES RETURNING id").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2176.
#[test]
fn should_change_a_column_to_an_enum_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TYPE mood AS ENUM ('sad', 'ok')",
        "CREATE TABLE e (id INT, c TEXT DEFAULT 'ok')",
        "INSERT INTO e VALUES (1, 'sad')",
    ]);
    let script = [
        sql("ALTER TABLE e ALTER COLUMN c TYPE mood").fails("42804"),
        sql("ALTER TABLE e ALTER COLUMN c TYPE mood USING c::mood").fails("42804"),
        sql("ALTER TABLE e ALTER COLUMN c DROP DEFAULT").completes("ALTER TABLE"),
        sql("ALTER TABLE e ALTER COLUMN c TYPE mood USING c::mood").completes("ALTER TABLE"),
        sql("SELECT c, pg_typeof(c) FROM e").returns(&["sad|mood"]),
        sql("INSERT INTO e VALUES (2, 'x')").fails("22P02"),
        sql("INSERT INTO e VALUES (2, 'ok')").completes("INSERT 0 1"),
        sql("SELECT id, c FROM e ORDER BY c DESC").returns(&["2|ok", "1|sad"]),
        sql("ALTER TABLE e ALTER COLUMN c TYPE TEXT").completes("ALTER TABLE"),
        sql("SELECT c, pg_typeof(c) FROM e ORDER BY id").returns(&["sad|text", "ok|text"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2176.
#[test]
fn should_keep_a_domain_only_while_the_column_has_it() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE DOMAIN pos AS INT CHECK (VALUE > 0)",
        "CREATE TABLE p (id INT, a INT DEFAULT 4, b TEXT)",
        "INSERT INTO p VALUES (1, 5, '7')",
    ]);
    let script = [
        sql("ALTER TABLE p ALTER COLUMN a TYPE pos, ALTER COLUMN b TYPE pos USING b::int")
            .completes("ALTER TABLE"),
        sql("INSERT INTO p VALUES (2, 1, -1)").fails("23514"),
        sql("INSERT INTO p (id) VALUES (3) RETURNING *").returns(&["3|4|NULL"]),
        sql("ALTER TABLE p ALTER COLUMN a TYPE BIGINT").completes("ALTER TABLE"),
        sql("UPDATE p SET a = -1 WHERE id = 1").completes("UPDATE 1"),
        sql("SELECT * FROM p ORDER BY id").returns(&["1|-1|7", "3|4|NULL"]),
        sql("ALTER TABLE p ALTER COLUMN a TYPE pos").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2412, #2615.
#[test]
fn should_convert_quoted_defaults_from_the_first_type() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE c1 (id INT, a INT DEFAULT '7', d TIMESTAMP DEFAULT '2024-01-02 03:04:05', e FLOAT8 DEFAULT '2.5', g NUMERIC(4,1) DEFAULT 2.55)"]);
    let script = [
        sql("ALTER TABLE c1 ALTER COLUMN a TYPE TEXT").completes("ALTER TABLE"),
        sql("ALTER TABLE c1 ALTER COLUMN a TYPE INT USING a::int").completes("ALTER TABLE"),
        sql("ALTER TABLE c1 ALTER COLUMN d TYPE DATE").completes("ALTER TABLE"),
        sql("ALTER TABLE c1 ALTER COLUMN d TYPE TIMESTAMP").completes("ALTER TABLE"),
        sql("ALTER TABLE c1 ALTER COLUMN e TYPE INT").completes("ALTER TABLE"),
        sql("ALTER TABLE c1 ALTER COLUMN g TYPE NUMERIC(6,3)").completes("ALTER TABLE"),
        sql("INSERT INTO c1 (id) VALUES (1) RETURNING a, d, e, g")
            .returns(&["7|2024-01-02 03:04:05|2|2.550"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2615.
#[test]
fn should_keep_a_default_that_does_not_fit_the_new_type() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE d (id INT, c INT DEFAULT 100000)"]);
    let script = [
        sql("ALTER TABLE d ALTER COLUMN c TYPE SMALLINT").completes("ALTER TABLE"),
        sql("INSERT INTO d (id) VALUES (1)").fails("22003"),
        sql("INSERT INTO d (id, c) VALUES (2, 7)").completes("INSERT 0 1"),
        sql("ALTER TABLE d ALTER COLUMN c TYPE BIGINT").completes("ALTER TABLE"),
        sql("INSERT INTO d (id) VALUES (3)").completes("INSERT 0 1"),
        sql("SELECT id, c FROM d ORDER BY id").returns(&["2|7", "3|100000"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2383.
#[test]
fn should_drop_a_foreign_key_before_the_type_of_its_column_changes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY, up BIGINT REFERENCES p (id))",
        "INSERT INTO p VALUES (1, NULL), (2, 1)",
    ]);
    let script = [
        sql("ALTER TABLE p ALTER COLUMN up TYPE TEXT, DROP CONSTRAINT p_up_fkey")
            .completes("ALTER TABLE"),
        sql("SELECT id, up FROM p ORDER BY id").returns(&["1|NULL", "2|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2383.
#[test]
fn should_not_look_up_the_keys_that_a_type_change_leaves_alone() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE p (id INT PRIMARY KEY)", "CREATE TABLE c (p_id INT REFERENCES p (id), note TEXT CHECK (note > '0'), n NUMERIC CHECK (n > '0'))", "INSERT INTO p VALUES (1)", "INSERT INTO c VALUES (1, 'a', 5)"]);
    let script = [
        sql("ALTER TABLE c ALTER COLUMN note TYPE VARCHAR(20), ALTER COLUMN n TYPE INT")
            .completes("ALTER TABLE"),
        sql("INSERT INTO c VALUES (1, 'b', 7)").completes("INSERT 0 1"),
        sql("INSERT INTO c VALUES (1, 'b', 0)").fails("23514"),
        sql("INSERT INTO c VALUES (2, 'b', 7)").fails("23503"),
        sql("SELECT * FROM c ORDER BY n").returns(&["1|a|5", "1|b|7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2176.
#[test]
fn should_change_a_column_of_another_type_to_a_domain() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE DOMAIN short AS TEXT CHECK (length(VALUE) < 2)",
        "CREATE TABLE fits (x INT)",
        "INSERT INTO fits VALUES (7)",
        "CREATE TABLE breaks (x INT)",
        "INSERT INTO breaks VALUES (77)",
    ]);
    let script = [
        sql("ALTER TABLE fits ALTER COLUMN x TYPE short").completes("ALTER TABLE"),
        sql("SELECT x, pg_typeof(x) FROM fits").returns(&["7|short"]),
        sql("INSERT INTO fits VALUES ('88')").fails("23514"),
        sql("ALTER TABLE breaks ALTER COLUMN x TYPE short").fails("23514"),
        sql("SELECT x, pg_typeof(x) FROM breaks").returns(&["77|integer"]),
        sql("INSERT INTO breaks VALUES (100)").completes("INSERT 0 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2412.
#[test]
fn should_write_a_time_stamp_default_that_became_text_in_the_inserting_zone() {
    // Arrange
    let mut database = Database::with(&[
        "SET TIME ZONE 'Asia/Tokyo'",
        "CREATE TABLE d (i INT, c TIMESTAMPTZ DEFAULT '2026-01-01 00:00+00')",
    ]);
    let script = [
        sql("ALTER TABLE d ALTER COLUMN c TYPE TEXT").completes("ALTER TABLE"),
        sql("SET TIME ZONE 'UTC'").completes("SET"),
        sql("INSERT INTO d (i) VALUES (1)").completes("INSERT 0 1"),
        sql("SELECT c FROM d").returns(&["2026-01-01 00:00:00+00"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2457.
#[test]
fn should_rotate_three_columns_with_the_values_from_before_the_statement() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (a TEXT, b TEXT, c TEXT)",
        "INSERT INTO t VALUES ('a', 'b', 'c')",
    ]);
    let script = [
        sql("ALTER TABLE t ALTER COLUMN a TYPE TEXT USING b, ALTER COLUMN b TYPE TEXT USING c, ALTER COLUMN c TYPE TEXT USING a").completes("ALTER TABLE"),
        sql("SELECT a, b, c FROM t").returns(&["b|c|a"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2457.
#[test]
fn should_exchange_two_columns_that_change_their_types() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (a INT, b TEXT)",
        "INSERT INTO t VALUES (1, '2')",
    ]);
    let script = [
        sql("ALTER TABLE t ALTER COLUMN a TYPE TEXT USING b, ALTER COLUMN b TYPE INT USING a")
            .completes("ALTER TABLE"),
        sql("SELECT a, b, pg_typeof(a), pg_typeof(b) FROM t").returns(&["2|1|text|integer"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2457.
#[test]
fn should_leave_the_table_when_one_conversion_of_the_statement_fails() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (a TEXT, b TEXT)",
        "INSERT INTO t VALUES ('1', 'x')",
    ]);
    let script = [
        sql("ALTER TABLE t ALTER COLUMN a TYPE TEXT USING b, ALTER COLUMN b TYPE INT USING b::int")
            .fails("22P02"),
        sql("SELECT a, b, pg_typeof(b) FROM t").returns(&["1|x|text"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2176.
#[test]
fn should_answer_the_domain_only_for_a_column_that_is_declared_with_it() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE DOMAIN dm AS INT",
        "CREATE TABLE a (k INT, v dm)",
        "CREATE TABLE b (k INT, v INT)",
        "INSERT INTO a VALUES (1, 1)",
        "INSERT INTO b VALUES (1, 1)",
    ]);
    let script = [
        sql("SELECT pg_typeof(a.v), pg_typeof(b.v), pg_typeof(a.v + 1) FROM a JOIN b ON a.k = b.k")
            .returns(&["dm|integer|integer"]),
        sql("SELECT pg_typeof(x.v) FROM a x").returns(&["dm"]),
        sql("WITH a AS (SELECT 1 AS v) SELECT pg_typeof(v) FROM a").returns(&["integer"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
