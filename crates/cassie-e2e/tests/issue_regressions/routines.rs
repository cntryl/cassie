//! Open issues about routines: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2159.
#[test]
fn should_drop_a_function_that_is_named_with_its_arguments() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE FUNCTION fk() RETURNS INT AS '5'",
        "CREATE FUNCTION fa(a INT) RETURNS INT AS 'a'",
    ]);
    let script = [
        sql("DROP FUNCTION IF EXISTS fk()").completes("DROP FUNCTION"),
        sql("SELECT fk()").fails("42883"),
        sql("DROP FUNCTION fa(int)").completes("DROP FUNCTION"),
        sql("SELECT fa(1)").fails("42883"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2164.
#[test]
fn should_refuse_a_table_creating_query_in_a_procedure_before_publication() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "INSERT INTO t VALUES (1), (2)",
    ]);
    let script = [
        sql(r#"CREATE PROCEDURE p() AS "CREATE TABLE c AS SELECT id FROM t""#).fails("0A000"),
        sql("CALL p()").fails("42883"),
        sql("SELECT id FROM c ORDER BY id").fails("42P01"),
        sql("SELECT id FROM t ORDER BY id").returns(&["1", "2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2226.
#[test]
fn should_read_the_outer_id_column_in_a_function_body() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE parent (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE child (parent_id INT, w INT)",
        "INSERT INTO parent VALUES (1, 1), (2, 2), (3, 3)",
        "INSERT INTO child VALUES (1, 1), (2, 2)",
        "CREATE FUNCTION kids(a INT) RETURNS BIGINT STABLE AS '(SELECT count(*) FROM parent \
         WHERE EXISTS (SELECT 1 FROM child WHERE parent_id = id))'",
    ]);
    let statement = sql("SELECT kids(1)").returns(&["2"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2249.
#[test]
fn should_accept_expressions_as_arguments_of_call() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE lg (v INT)",
        "CREATE PROCEDURE p(a INT) AS 'INSERT INTO lg (v) VALUES (a)'",
    ]);
    let script = [
        sql("CALL p(1 + 1)").completes("CALL"),
        sql("SELECT v FROM lg").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2256.
#[test]
fn should_call_a_user_function_in_a_data_changing_with_query() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY, c INT)",
        "CREATE FUNCTION plus1(a INT) RETURNS INT IMMUTABLE AS 'a + 1'",
    ]);
    let statement =
        sql("WITH u AS (INSERT INTO p VALUES (plus1(8), 1) RETURNING id) SELECT * FROM u")
            .returns(&["9"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2257.
#[test]
fn should_resolve_a_table_reading_function_in_a_join_condition() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE q (pid INT, w INT)",
        "INSERT INTO p VALUES (1), (2)",
        "INSERT INTO q VALUES (1, 6), (2, 7)",
        "CREATE FUNCTION tot(a INT) RETURNS INT STABLE AS '(SELECT max(w) FROM q WHERE pid = \
         a)'",
    ]);
    let statement = sql("SELECT p.id, q.w FROM p JOIN q ON q.w = tot(p.id) ORDER BY 1")
        .returns(&["1|6", "2|7"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2279.
#[test]
fn should_read_a_named_argument_in_a_procedure() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "INSERT INTO t VALUES (1, 1), (2, 1)",
        "CREATE PROCEDURE p(x INT) AS 'UPDATE t SET a = a + 1 WHERE id = x'",
    ]);
    let script = [
        sql("CALL p(1)").completes("CALL"),
        sql("SELECT id, a FROM t ORDER BY id").returns(&["1|2", "2|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2284.
#[test]
fn should_resolve_a_table_reading_function_in_an_updated_subscript() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE nov (id INT)",
        "INSERT INTO nov VALUES (1), (2)",
        "CREATE TABLE arr (id INT, a INT[])",
        "INSERT INTO arr VALUES (1, '{1,2,3}')",
        "CREATE FUNCTION two() RETURNS INT STABLE AS '(SELECT count(*)::int FROM nov)'",
    ]);
    let script = [
        sql("UPDATE arr SET a[two()] = 9").completes("UPDATE 1"),
        sql("SELECT a FROM arr").returns(&["{1,9,3}"]),
        sql("UPDATE arr SET a[1:two()] = ARRAY[7, 8]").completes("UPDATE 1"),
        sql("SELECT a FROM arr").returns(&["{7,8,3}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2337.
#[test]
fn should_keep_the_sqlstate_of_an_error_inside_call() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "INSERT INTO t VALUES (1)",
        r#"CREATE PROCEDURE dv() AS "INSERT INTO t (id) VALUES (1)""#,
    ]);
    let statement = sql("CALL dv()").fails("23505");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2361.
#[test]
fn should_accept_a_type_with_a_length_as_a_procedure_argument() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE a (id INT, v NUMERIC(10,2))"]);
    let script = [
        sql(r#"CREATE PROCEDURE z2 (n NUMERIC(10,2)) AS "INSERT INTO a VALUES (2, $1)""#)
            .completes("CREATE PROCEDURE"),
        sql(r#"CREATE PROCEDURE z3 (n VARCHAR(5)) AS "INSERT INTO a VALUES (3, 3)""#)
            .completes("CREATE PROCEDURE"),
        sql("CALL z2(1.5)").completes("CALL"),
        sql("SELECT id, v FROM a").returns(&["2|1.50"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2444.
#[test]
fn should_read_fields_of_a_jsonb_argument_in_a_function() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id BIGINT PRIMARY KEY, doc JSONB)",
        r#"INSERT INTO t VALUES (1, '{"n": 1, "a": {"b": 2}}')"#,
        "CREATE FUNCTION f1(d JSONB) RETURNS TEXT IMMUTABLE AS 'd ->> ''n'''",
        "CREATE FUNCTION f2(d JSONB) RETURNS JSONB IMMUTABLE AS 'd -> ''a'''",
    ]);
    let script = [
        sql("SELECT f1(doc), f2(doc), doc ->> 'n', doc -> 'a' FROM t")
            .returns(&[r#"1|{"b": 2}|1|{"b": 2}"#]),
        sql(r#"SELECT f1('{"n": 1}'::jsonb)"#).returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2498.
#[test]
fn should_convert_call_arguments_to_the_declared_types() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1, 9), (2, 10), (3, 100)",
        r#"CREATE PROCEDURE ua(x INT) AS "UPDATE t SET v = v + $1""#,
        r#"CREATE PROCEDURE deq(x INT) AS "DELETE FROM t WHERE id = $1""#,
        r#"CREATE PROCEDURE pi(x INT) AS "UPDATE t SET v = $1 WHERE id = 3""#,
    ]);
    let script = [
        sql("CALL ua('5')").completes("CALL"),
        sql("SELECT id, v FROM t ORDER BY id").returns(&["1|14", "2|15", "3|105"]),
        sql("CALL deq('1')").completes("CALL"),
        sql("SELECT count(*) FROM t").returns(&["2"]),
        sql("CALL deq(2.4)").fails("42883"),
        sql("CALL ua('invalid')").fails("22P02"),
        sql("SELECT id, v FROM t ORDER BY id").returns(&["2|15", "3|105"]),
        sql("CALL pi('7')").completes("CALL"),
        sql("SELECT v FROM t WHERE id = 3").returns(&["7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2498.
#[test]
fn should_convert_quoted_boolean_date_timestamp_numeric_call_arguments() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE typed_args (id INT PRIMARY KEY, b BOOLEAN, d DATE, ts TIMESTAMP, \
         n NUMERIC(8,2))",
        "INSERT INTO typed_args (id) VALUES (1)",
        r#"CREATE PROCEDURE set_bool(v BOOLEAN) AS "UPDATE typed_args SET b = $1 WHERE id = 1""#,
        r#"CREATE PROCEDURE set_date(v DATE) AS "UPDATE typed_args SET d = $1 WHERE id = 1""#,
        r#"CREATE PROCEDURE set_timestamp(v TIMESTAMP) AS "UPDATE typed_args SET ts = $1 WHERE id = 1""#,
        r#"CREATE PROCEDURE set_numeric(v NUMERIC) AS "UPDATE typed_args SET n = $1 WHERE id = 1""#,
    ]);
    let script = [
        sql("CALL set_bool('true')").completes("CALL"),
        sql("CALL set_date('2024-02-03')").completes("CALL"),
        sql("CALL set_timestamp('2024-02-03 04:05:06')").completes("CALL"),
        sql("CALL set_numeric('12.34')").completes("CALL"),
        sql("SELECT b, d, ts, n FROM typed_args WHERE id = 1")
            .returns(&["t|2024-02-03|2024-02-03 04:05:06|12.34"]),
        sql("CALL set_bool('not-a-bool')").fails("22P02"),
        sql("SELECT b, d, ts, n FROM typed_args WHERE id = 1")
            .returns(&["t|2024-02-03|2024-02-03 04:05:06|12.34"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2500.
#[test]
fn should_keep_built_in_functions_beside_a_user_function() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE FUNCTION lower(x INT) RETURNS INT AS "x""#]);
    let script = [
        sql("SELECT lower('A')").returns(&["a"]),
        sql("SELECT lower(7), lower('ABC'::text)").returns(&["7|abc"]),
        sql("SELECT public.lower(7)").returns(&["7"]),
        sql("SELECT upper('a'), lower('ABC')").returns(&["A|abc"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2501.
#[test]
fn should_refuse_a_function_call_whose_argument_types_do_not_match() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE FUNCTION eq(x INT) RETURNS BOOLEAN AS "x = 10""#,
        r#"CREATE FUNCTION up(x TEXT) RETURNS TEXT AS "x || 'a'""#,
    ]);
    let script = [
        sql("SELECT eq(10.4)").fails("42883"),
        sql("SELECT eq(10), eq('10'), eq(10::smallint)").returns(&["t|t|t"]),
        sql("SELECT eq(10::bigint)").fails("42883"),
        sql("SELECT up(5)").fails("42883"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
