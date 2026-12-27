//! Open issues about types: each test shows the right answers.

use crate::support_sql_script::{on, sql, Database};

/// Refs #2090.
#[test]
fn should_refuse_to_commit_a_value_that_a_new_domain_constraint_refuses() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE DOMAIN pos AS INT",
        "CREATE TABLE t (id INT PRIMARY KEY, v pos)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO t VALUES (1, -5)").completes("INSERT 0 1"),
        on(
            "b",
            "ALTER DOMAIN pos ADD CONSTRAINT pos_check CHECK (VALUE > 0)",
        )
        .completes("ALTER DOMAIN"),
        sql("COMMIT").fails("40001").or_fails("23514"),
        sql("SELECT id, v FROM t").returns_nothing(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2308.
#[test]
fn should_write_large_numbers_or_single_addresses_as_postgresql_does() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT 1e15::float8::text, 1e20::float8::text").returns(&["1e+15|1e+20"]),
        sql("SELECT (1e15)::text, (1e20)::text, 1.50::text")
            .returns(&["1000000000000000|100000000000000000000|1.50"]),
        sql("SELECT '192.168.0.1'::inet::text").returns(&["192.168.0.1/32"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2341.
#[test]
fn should_round_a_constant_that_is_cast_to_an_integer_type() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT)"]);
    let script = [
        sql("SELECT 2.5::int, CAST(-2.5 AS INT), CAST(-0.5 AS SMALLINT), CAST(2.4 AS BIGINT)")
            .returns(&["3|-3|-1|2"]),
        sql("INSERT INTO t (id) VALUES (CAST(-2.5 AS INT))").completes("INSERT 0 1"),
        sql("SELECT id FROM t").returns(&["-3"]),
        sql("SELECT CAST(ARRAY[2.5::float8, -3.5] AS INT[])").returns(&["{2,-4}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2350.
#[test]
fn should_combine_a_name_value_with_text() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT coalesce('x'::text, current_user)").returns(&["x"]),
        sql("SELECT CASE WHEN true THEN current_user ELSE 'x'::text END").returns(&["root"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2360.
#[test]
fn should_convert_an_unqualified_source_column_by_its_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE sr (f DOUBLE PRECISION)",
        "INSERT INTO sr VALUES (1e20)",
        "CREATE TABLE o (n TEXT)",
        "INSERT INTO o VALUES ('x')",
    ]);
    let script = [
        sql("UPDATE o SET n = f::text FROM sr").completes("UPDATE 1"),
        sql("SELECT n FROM o").returns(&["1e+20"]),
        sql("UPDATE o SET n = sr.f::text FROM sr").completes("UPDATE 1"),
        sql("SELECT n FROM o").returns(&["1e+20"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2375.
#[test]
fn should_accept_double_precision_arrays_as_a_column_type() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE z (f DOUBLE PRECISION[])").completes("CREATE TABLE"),
        sql("INSERT INTO z VALUES ('{1.5}')").completes("INSERT 0 1"),
        sql("SELECT f FROM z").returns(&["{1.5}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2387.
#[test]
fn should_store_other_types_in_a_name_column() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE nm (n NAME)"]);
    let script = [
        sql("INSERT INTO nm VALUES (true)").completes("INSERT 0 1"),
        sql("INSERT INTO nm VALUES (1.5::float)").completes("INSERT 0 1"),
        sql("INSERT INTO nm VALUES (ARRAY[1, 2])").completes("INSERT 0 1"),
        sql("SELECT n FROM nm ORDER BY n").returns(&["1.5", "t", "{1,2}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2404.
#[test]
fn should_keep_every_digit_of_a_numeric_default() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE nd (id INT, a NUMERIC DEFAULT 12345678901234567890.123, b NUMERIC(30,3) \
         DEFAULT 12345678901234567890.123, c NUMERIC)",
        "ALTER TABLE nd ALTER COLUMN c SET DEFAULT 12345678901234567890.123",
    ]);
    let script = [
        sql("INSERT INTO nd (id) VALUES (1)").completes("INSERT 0 1"),
        sql("SELECT a, b, c FROM nd").returns(&[
            "12345678901234567890.123|12345678901234567890.123|12345678901234567890.123",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2408.
#[test]
fn should_calculate_with_the_decimal_type_of_a_mixed_expression() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, n INT, m NUMERIC)",
        "INSERT INTO t VALUES (1, 7, 0)",
    ]);
    let script = [
        sql("UPDATE t SET m = CASE WHEN id = 1 THEN n ELSE 1.5 END / 2").completes("UPDATE 1"),
        sql("SELECT m = 3.5 FROM t").returns(&["t"]),
        sql("SELECT greatest(n, 1.5) / 2 = 3.5 FROM t").returns(&["t"]),
        sql("SELECT nullif(n, 1.5) / 2 = 3.5 FROM t").returns(&["t"]),
        sql(
            "SELECT count(*) FROM t a JOIN t b ON CASE WHEN a.id = 1 THEN a.n ELSE 1.5 END / 2 \
             = 3.5",
        )
        .returns(&["1"]),
        sql(
            "SELECT count(*) FROM t a LEFT JOIN t b ON CASE WHEN a.id = 1 THEN 1.5 ELSE b.n END \
             / 2 = 0.75 WHERE b.id IS NOT NULL",
        )
        .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2451.
#[test]
fn should_convert_a_float_to_numeric_without_a_trailing_zero() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (f FLOAT, n NUMERIC)",
        "INSERT INTO e VALUES (42, 1)",
    ]);
    let script = [
        sql("UPDATE e SET n = f").completes("UPDATE 1"),
        sql("SELECT n, n::text FROM e").returns(&["42|42"]),
        sql("UPDATE e SET n = 1.5::float8 * 2").completes("UPDATE 1"),
        sql("SELECT n FROM e").returns(&["3"]),
        sql("SELECT 'NaN'::numeric::float8").returns(&["NaN"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2533.
#[test]
fn should_accept_a_built_in_type_name_in_double_quotes() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE du (id INT PRIMARY KEY)"]);
    let script = [
        sql(r#"SELECT 1::"int4""#).returns(&["1"]),
        sql(r#"SELECT 23::"regtype""#).returns(&["integer"]),
        sql(r#"SELECT 'du'::"regclass""#).returns(&["du"]),
        sql(r#"SELECT '{1}'::"int4"[]"#).returns(&["{1}"]),
        sql(r#"SELECT 'a'::"name""#).returns(&["a"]),
        sql(r#"SELECT 'a'::pg_catalog."varchar""#).returns(&["a"]),
        sql("SELECT 1::PG_CATALOG.INT4").returns(&["1"]),
        sql(r#"SELECT 1::"INT4""#).fails("42704"),
        sql(r#"SELECT 1::"PG_CATALOG"."int4""#).fails("42704"),
        sql(r#"SELECT ARRAY[[1, 2]]::"int4"[][]"#).returns(&["{{1,2}}"]),
        sql(r#"CREATE TABLE typed (k "int4", v pg_catalog."varchar")"#).completes("CREATE TABLE"),
        sql("INSERT INTO typed VALUES (8, 'quoted')").completes("INSERT 0 1"),
        sql(r#"CREATE FUNCTION typed_id(x "int4") RETURNS "int4" AS 'x'"#)
            .completes("CREATE FUNCTION"),
        sql("SELECT typed_id(k), v FROM typed").returns(&["8|quoted"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2553.
#[test]
fn should_accept_casts_to_temporal_types_inside_values() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE users (id INT PRIMARY KEY, score DOUBLE PRECISION, at TIMESTAMPTZ)",
        "INSERT INTO users VALUES (1, 0, '2024-01-01 00:00+00'), (2, 0, NULL)",
    ]);
    let script = [
        sql("SELECT * FROM (VALUES ('2024-01-01+00'::timestamptz)) v(a)")
            .returns(&["2024-01-01 00:00:00+00"]),
        sql("SELECT * FROM (VALUES ('1 day'::interval)) v(a)").returns(&["1 day"]),
        sql("SELECT * FROM (VALUES ('01:00+00'::timetz)) v(a)").returns(&["01:00:00+00"]),
        sql("SELECT * FROM (VALUES (NULL::timestamptz)) v(a)").returns(&["NULL"]),
        sql(
            "WITH \"_data\" (\"id\", \"score\", \"at\") AS (VALUES (1::BIGINT, 10::DOUBLE \
             PRECISION, NULL::TIMESTAMPTZ), (2::BIGINT, 20::DOUBLE PRECISION, \
             NULL::TIMESTAMPTZ)) UPDATE \"users\" AS \"user\" SET \"score\" = _data.\"score\" \
             FROM _data WHERE \"user\".\"id\" = _data.\"id\"",
        )
        .completes("UPDATE 2"),
        sql("SELECT id, score FROM users ORDER BY id").returns(&["1|10", "2|20"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2558.
#[test]
fn should_find_an_enum_whose_name_has_capitals() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE TYPE "Role" AS ENUM ('USER', 'ADMIN')"#]);
    let script = [
        sql(r#"CREATE TABLE q (id INT PRIMARY KEY, r "Role" DEFAULT 'USER')"#)
            .completes("CREATE TABLE"),
        sql("INSERT INTO q (id) VALUES (1)").completes("INSERT 0 1"),
        sql("SELECT r FROM q").returns(&["USER"]),
        sql(r#"SELECT 'USER'::"Role""#).returns(&["USER"]),
        sql(r#"SELECT CAST('USER' AS public."Role")"#).returns(&["USER"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2558.
#[test]
fn should_find_a_domain_whose_name_has_capitals() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE DOMAIN "Pos" AS INT CHECK (VALUE > 0)"#]);
    let script = [
        sql(r#"CREATE TABLE q4 (id INT PRIMARY KEY, p "Pos")"#).completes("CREATE TABLE"),
        sql("INSERT INTO q4 VALUES (1, 5)").completes("INSERT 0 1"),
        sql("INSERT INTO q4 VALUES (2, -5)").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2558.
#[test]
fn should_find_a_composite_type_whose_name_has_capitals() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE TYPE "Pt" AS (a INT, b TEXT)"#]);
    let script = [
        sql(r#"CREATE TABLE q5 (id INT PRIMARY KEY, p "Pt")"#).completes("CREATE TABLE"),
        sql("INSERT INTO q5 VALUES (1, ROW(1, 'x'))").completes("INSERT 0 1"),
        sql("SELECT p FROM q5").returns(&["(1,x)"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2607.
#[test]
fn should_refuse_only_the_casts_that_postgresql_refuses() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT 7::smallint::boolean").fails("42846"),
        sql("SELECT 7::bigint::boolean").fails("42846"),
        sql("SELECT 7::double precision::boolean").fails("42846"),
        sql("SELECT true::bigint").fails("42846"),
        sql("SELECT true::smallint").fails("42846"),
        sql("SELECT true::double precision").fails("42846"),
        sql("SELECT 7::int::jsonb").fails("42846"),
        sql("SELECT 7::numeric::json").fails("42846"),
        sql("SELECT true::jsonb").fails("42846"),
        sql("SELECT '{1,2}'::int[]::jsonb").fails("42846"),
        sql("SELECT '1'::jsonb::interval").fails("42846"),
        // PostgreSQL 19 casts between UUID and BYTEA.
        sql("SELECT '00000000-0000-0000-0000-00000000000a'::uuid::bytea")
            .returns(&["\\x0000000000000000000000000000000a"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2607.
#[test]
fn should_round_trip_a_uuid_through_sixteen_bytes() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT u::bytea::uuid FROM (SELECT '00000000-0000-0000-0000-00000000000a'::uuid AS u) s")
            .returns(&["00000000-0000-0000-0000-00000000000a"]),
        sql(r"SELECT '\x0102'::bytea::uuid").fails("22P03"),
        sql("SELECT '{1,2}'::int[]::bytea").fails("42846"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2607.
#[test]
fn should_refuse_date_functions_over_text() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT extract(day FROM '2024-01-10'::text)").fails("42883"),
        sql("SELECT '2024-01-10'::text + interval '1 month'").fails("42883"),
        sql("SELECT date_trunc('month', '2024-01-10'::text)").fails("42883"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2607.
#[test]
fn should_cut_json_text_to_the_length_of_varchar() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT '[1,2]'::jsonb::varchar(3)").returns(&["[1,"]),
        sql("SELECT length('{1,2}'::int[]::varchar(3))").returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2607.
#[test]
fn should_cast_nan_from_numeric_to_double_precision() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT 'NaN'::numeric::float8").returns(&["NaN"]),
        sql("SELECT 'infinity'::timestamp::time").returns(&["NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2609.
#[test]
fn should_store_nan_or_infinity_in_a_double_precision_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE f (i INT PRIMARY KEY, x DOUBLE PRECISION, r REAL, n NUMERIC)",
        "INSERT INTO f (i, r) VALUES (1, 'NaN'), (2, 'Infinity')",
        "INSERT INTO f (i, n) VALUES (3, 'NaN')",
        "INSERT INTO f (i, x) VALUES (9, 1.5)",
    ]);
    let script = [
        sql("INSERT INTO f (i, x) VALUES (4, 'NaN')").completes("INSERT 0 1"),
        sql("INSERT INTO f (i, x) VALUES (5, 'Infinity'::float8)").completes("INSERT 0 1"),
        sql("INSERT INTO f (i, x) SELECT 6, r FROM f WHERE i = 1").completes("INSERT 0 1"),
        sql("COPY f (i, x) FROM STDIN")
            .copy_input("7\t-Infinity\n")
            .completes("COPY 1"),
        sql("UPDATE f SET x = '-Infinity' WHERE i = 3").completes("UPDATE 1"),
        sql("SELECT i, x FROM f WHERE x IS NOT NULL ORDER BY x, i").returns(&[
            "3|-Infinity",
            "7|-Infinity",
            "9|1.5",
            "5|Infinity",
            "4|NaN",
            "6|NaN",
        ]),
        sql("SELECT i FROM f WHERE x > 1.5 ORDER BY i").returns(&["4", "5", "6"]),
        sql("SELECT i FROM f WHERE x = 'NaN' ORDER BY i").returns(&["4", "6"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2609.
#[test]
fn should_create_a_table_with_nan_in_a_double_precision_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE f (i INT PRIMARY KEY, r REAL)",
        "INSERT INTO f VALUES (1, 'NaN'), (2, 'Infinity')",
    ]);
    let script = [
        sql("CREATE TABLE g AS SELECT 'NaN'::float8 AS x").completes("SELECT 1"),
        sql("SELECT x FROM g").returns(&["NaN"]),
        sql("ALTER TABLE f ALTER COLUMN r TYPE DOUBLE PRECISION").completes("ALTER TABLE"),
        sql("SELECT r FROM f ORDER BY i")
            .names(&["r"])
            .types(&[701])
            .returns(&["NaN", "Infinity"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_take_the_first_character_type_in_a_choice() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [sql("SELECT pg_typeof(coalesce('a'::varchar, 'x'::text)), pg_typeof(coalesce('a'::text, 'x'::varchar)), pg_typeof(greatest('a'::varchar, 'x'))").returns(&["character varying|text|character varying"]), sql("SELECT pg_typeof(CASE WHEN true THEN 'a'::varchar ELSE 'b'::text END), pg_typeof(CASE WHEN true THEN 'a'::text ELSE 'b'::varchar END)").returns(&["text|character varying"]), sql("SELECT 12345::varchar(2), 1.5::varchar(2), true::varchar(2), 9223372036854775808::varchar(5)").returns(&["12|1.|tr|92233"]), sql("SELECT pg_typeof(nullif('a'::varchar, 'x'))").returns(&["text"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
