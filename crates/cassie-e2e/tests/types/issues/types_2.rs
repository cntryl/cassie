//! Further open issues about types: each test shows the right answers.

use crate::support_sql_script::{on, sql, Database};

/// Refs #2090.
#[test]
fn should_not_commit_an_enum_label_that_was_renamed_meanwhile() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TYPE mood AS ENUM ('a', 'b')",
        "CREATE TABLE t (id INT PRIMARY KEY, v mood)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO t VALUES (1, 'a')").completes("INSERT 0 1"),
        on("b", "ALTER TYPE mood RENAME VALUE 'a' TO 'c'").completes("ALTER TYPE"),
        sql("COMMIT").completes("COMMIT").or_fails("40001"),
        sql("SELECT count(*) FROM t WHERE v::text = 'a'").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2090.
#[test]
fn should_commit_when_only_an_unrelated_type_has_changed() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE DOMAIN pos AS INT",
        "CREATE DOMAIN other AS INT",
        "CREATE TABLE t (id INT PRIMARY KEY, v pos)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO t VALUES (1, -5)").completes("INSERT 0 1"),
        on(
            "b",
            "ALTER DOMAIN other ADD CONSTRAINT other_check CHECK (VALUE > 0)",
        )
        .completes("ALTER DOMAIN"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id, v FROM t").returns(&["1|-5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2308.
#[test]
fn should_show_a_single_address_of_an_inet_column_without_its_netmask() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n (a INET)",
        "INSERT INTO n VALUES ('192.168.0.1')",
    ]);
    let statement = sql("SELECT a, a::text FROM n").returns(&["192.168.0.1|192.168.0.1/32"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2350.
#[test]
fn should_accept_a_name_beside_text_in_every_common_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE aud (id INT PRIMARY KEY, who VARCHAR(20))",
        "INSERT INTO aud VALUES (1, NULL), (2, 'bob')",
    ]);
    let script = [
        sql("SELECT pg_typeof(coalesce('x'::text, current_user))").returns(&["text"]),
        sql("SELECT id, coalesce(who, current_user) FROM aud ORDER BY id")
            .returns(&["1|root", "2|bob"]),
        sql("SELECT greatest('a'::text, current_user), least('z'::varchar, current_user)")
            .returns(&["root|root"]),
        sql("SELECT nullif('x'::text, current_user), nullif(current_user, 'root'::text)")
            .returns(&["x|NULL"]),
        sql("SELECT ARRAY[current_user, 'x'::text], ARRAY['x'::varchar, current_user]")
            .returns(&["{root,x}|{x,root}"]),
        sql("SELECT 'x'::text UNION ALL SELECT current_user ORDER BY 1").returns(&["root", "x"]),
        sql("SELECT 'x'::varchar UNION ALL SELECT current_user ORDER BY 1").returns(&["root", "x"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2360.
#[test]
fn should_read_an_unqualified_source_column_by_its_type_in_every_clause() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE sr (f DOUBLE PRECISION)",
        "INSERT INTO sr VALUES (1e20)",
        "CREATE TABLE o (n TEXT)",
        "INSERT INTO o VALUES ('x')",
    ]);
    let script = [
        sql("UPDATE o SET n = f::text FROM sr RETURNING n, f::text").returns(&["1e+20|1e+20"]),
        sql("UPDATE o SET n = '1e+20' FROM sr WHERE f::text = '1e+20' RETURNING n")
            .returns(&["1e+20"]),
        sql("UPDATE o SET n = f FROM sr RETURNING n").returns(&["1e+20"]),
        sql("DELETE FROM o USING sr WHERE f::text = '1e+20' RETURNING n, f::text")
            .returns(&["1e+20|1e+20"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2375.
#[test]
fn should_accept_type_names_of_several_words_as_arrays() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(
            "CREATE TABLE z (a CHARACTER VARYING(5)[], b TIMESTAMP WITH TIME ZONE[], \
             c TIME WITHOUT TIME ZONE[], d CHARACTER VARYING[], e TIMESTAMP WITHOUT TIME ZONE[])",
        )
        .completes("CREATE TABLE"),
        sql(
            "INSERT INTO z VALUES ('{ab}', '{2026-01-02 03:00+00}', '{10:00}', '{cd}', \
             '{2026-01-02 03:00}')",
        )
        .completes("INSERT 0 1"),
        sql("SELECT a, b, c, d, e FROM z").returns(&[concat!(
            r#"{ab}|{"2026-01-02 03:00:00+00"}|{10:00:00}|{cd}|"#,
            r#"{"2026-01-02 03:00:00"}"#
        )]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2375.
#[test]
fn should_accept_several_word_array_types_when_a_table_is_altered() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE z (id INT, x FLOAT8[], y VARCHAR[], p TEXT[], q TEXT[])"]);
    let script = [
        sql("ALTER TABLE z ADD COLUMN g DOUBLE PRECISION[]").completes("ALTER TABLE"),
        sql("ALTER TABLE z ADD COLUMN h CHARACTER VARYING[]").completes("ALTER TABLE"),
        sql("ALTER TABLE z ADD COLUMN i TIMESTAMP WITH TIME ZONE[]").completes("ALTER TABLE"),
        sql("ALTER TABLE z ADD COLUMN j TIME WITHOUT TIME ZONE[]").completes("ALTER TABLE"),
        sql("ALTER TABLE z ALTER COLUMN x TYPE DOUBLE PRECISION[]").completes("ALTER TABLE"),
        sql("ALTER TABLE z ALTER COLUMN y TYPE CHARACTER VARYING(5)[]").completes("ALTER TABLE"),
        sql(
            "ALTER TABLE z ALTER COLUMN p TYPE TIMESTAMP WITH TIME ZONE[] \
             USING p::TIMESTAMP WITH TIME ZONE[]",
        )
        .completes("ALTER TABLE"),
        sql(
            "ALTER TABLE z ALTER COLUMN q TYPE TIME WITHOUT TIME ZONE[] \
             USING q::TIME WITHOUT TIME ZONE[]",
        )
        .completes("ALTER TABLE"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2375.
#[test]
fn should_accept_several_word_array_types_as_function_arguments() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE FUNCTION zf(x DOUBLE PRECISION[]) RETURNS DOUBLE PRECISION[] AS 'x'")
            .completes("CREATE FUNCTION"),
        sql(
            "CREATE FUNCTION zt(c CHARACTER VARYING(5)[], ts TIMESTAMP WITH TIME ZONE[], \
             t TIME WITHOUT TIME ZONE[]) RETURNS CHARACTER VARYING(5)[] AS 'c'",
        )
        .completes("CREATE FUNCTION"),
        sql("SELECT zf('{1.5}')").returns(&["{1.5}"]),
        sql("SELECT zt('{abc}', '{2026-01-02 03:00+00}', '{10:00}')").returns(&["{abc}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2387.
#[test]
fn should_store_a_timestamptz_of_a_select_in_a_name_column_in_the_session_zone() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE nm (n NAME)"]);
    let script = [
        sql("SET TIME ZONE 'Asia/Kolkata'").completes("SET"),
        sql("INSERT INTO nm SELECT '2026-01-02 03:00+00'::timestamptz").completes("INSERT 0 1"),
        sql("SELECT n FROM nm").returns(&["2026-01-02 08:30:00+05:30"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

const LONG: &str = "12345678901234567890.123";

/// Refs #2404.
#[test]
fn should_keep_every_digit_when_an_update_sets_the_default() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE nd (id INT, a NUMERIC DEFAULT 12345678901234567890.123)",
        "INSERT INTO nd VALUES (1, 1)",
    ]);
    let script = [sql("UPDATE nd SET a = DEFAULT RETURNING a").returns(&[LONG])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2404.
#[test]
fn should_keep_every_digit_of_a_default_of_a_domain_or_an_array() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE DOMAIN dn AS NUMERIC DEFAULT 12345678901234567890.123")
            .completes("CREATE DOMAIN"),
        sql("CREATE TABLE nd (id INT, d dn, na NUMERIC[] DEFAULT \
             ARRAY[12345678901234567890.123])")
        .completes("CREATE TABLE"),
        sql("INSERT INTO nd (id) VALUES (1)").completes("INSERT 0 1"),
        sql("SELECT d, na FROM nd")
            .returns(&["12345678901234567890.123|{12345678901234567890.123}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2408.
#[test]
fn should_use_the_type_of_the_whole_expression_for_every_branch_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT, b BIGINT)",
        "INSERT INTO t VALUES (1, 7, 7)",
    ]);
    let script = [
        sql("SELECT least(n, 7.5) / 2 = 3.5, least(b, 7.5) / 2 = 3.5 FROM t").returns(&["t|t"]),
        sql("SELECT greatest(b, 1.5) / 2 = 3.5, greatest(n, 1.5::float8) / 2 = 3.5 FROM t")
            .returns(&["t|t"]),
        sql("SELECT CASE WHEN id = 1 THEN n ELSE 1.5::float8 END / 2 FROM t").returns(&["3.5"]),
        sql("SELECT CASE WHEN id = 1 THEN b ELSE 1.5 END / 2 = 3.5 FROM t").returns(&["t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2408.
#[test]
fn should_use_the_decimal_type_of_a_mixed_expression_in_writes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT, m NUMERIC)",
        "INSERT INTO t VALUES (1, 7, 0)",
    ]);
    let script = [
        sql(
            "INSERT INTO t VALUES (1, 7, 0) ON CONFLICT (id) DO UPDATE SET m = \
             greatest(excluded.n, 1.5) / 2 RETURNING m = 3.5",
        )
        .returns(&["t"]),
        sql("UPDATE t SET m = 0").completes("UPDATE 1"),
        sql(
            "MERGE INTO t USING (VALUES (1)) s(i) ON t.id = s.i WHEN MATCHED THEN UPDATE SET \
             m = CASE WHEN t.id = 1 THEN t.n ELSE 1.5 END / 2",
        )
        .completes("MERGE 1"),
        sql("SELECT m = 3.5 FROM t").returns(&["t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2516 for the check and #2007 for the defaults.
#[test]
fn should_use_the_decimal_type_of_a_mixed_expression_in_checks_as_well_as_defaults() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE ck (n INT CHECK (greatest(n, 1.5) / 2 = 3.5))").completes("CREATE TABLE"),
        sql("INSERT INTO ck VALUES (7)").completes("INSERT 0 1"),
        sql(
            "CREATE TABLE df (id INT, m NUMERIC DEFAULT greatest(7, 1.5) / 2, \
             c NUMERIC DEFAULT CASE WHEN true THEN 7 ELSE 1.5 END / 2)",
        )
        .completes("CREATE TABLE"),
        sql("INSERT INTO df (id) VALUES (1)").completes("INSERT 0 1"),
        sql("SELECT m = 3.5, c = 3.5 FROM df").returns(&["t|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2408.
#[test]
fn should_sort_as_well_as_group_by_the_decimal_value_of_a_mixed_expression() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 7), (2, 6)",
    ]);
    let script = [
        sql("SELECT id FROM t ORDER BY greatest(n, 1.5) / 2 DESC, id DESC").returns(&["1", "2"]),
        sql(
            "SELECT greatest(n, 1.5) / 2 = 3.5, count(*) FROM t GROUP BY greatest(n, 1.5) / 2 \
             ORDER BY greatest(n, 1.5) / 2",
        )
        .returns(&["f|1", "t|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2451.
#[test]
fn should_drop_the_trailing_zero_of_a_float_in_every_assignment() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (id INT PRIMARY KEY, f FLOAT, n NUMERIC, a NUMERIC[])",
        "INSERT INTO e VALUES (1, 42, 1, NULL)",
    ]);
    let script = [
        sql("SELECT f::numeric FROM e").returns(&["42"]),
        sql("INSERT INTO e (id, n) SELECT 2, f FROM e WHERE id = 1").completes("INSERT 0 1"),
        sql(
            "MERGE INTO e USING (VALUES (3, 1.5::float8 * 2)) s(i, v) ON e.id = s.i \
             WHEN NOT MATCHED THEN INSERT (id, n) VALUES (s.i, s.v)",
        )
        .completes("MERGE 1"),
        sql("INSERT INTO e (id, n) VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET n = e.f")
            .completes("INSERT 0 1"),
        sql("UPDATE e SET a = ARRAY[f, 2] WHERE id = 1").completes("UPDATE 1"),
        sql("INSERT INTO e (id, a) VALUES (4, ARRAY[3.0::float8, 4])").completes("INSERT 0 1"),
        sql("SELECT id, n, a FROM e ORDER BY id").returns(&[
            "1|42|{42,2}",
            "2|42|NULL",
            "3|3|NULL",
            "4|NULL|{3,4}",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2553.
#[test]
fn should_accept_every_scalar_type_as_a_cast_target_inside_values() {
    // Arrange
    let mut database = Database::with(&[]);
    let cases = [
        ("'1'::smallint", "1"),
        ("'1.5'::real", "1.5"),
        ("'2.5'::double precision", "2.5"),
        ("'1.25'::numeric", "1.25"),
        ("'a'::varchar(3)", "a"),
        ("'a'::char(3)", "a  "),
        ("'t'::boolean", "t"),
        ("'2026-01-02'::date", "2026-01-02"),
        ("'03:04:05'::time", "03:04:05"),
        ("'2026-01-02 03:04:05'::timestamp", "2026-01-02 03:04:05"),
        (
            "'00000000-0000-0000-0000-00000000000a'::uuid",
            "00000000-0000-0000-0000-00000000000a",
        ),
        (r"'\x01'::bytea", r"\x01"),
        (r#"'{"a":1}'::json"#, r#"{"a":1}"#),
        (r#"'{"a":1}'::jsonb"#, r#"{"a": 1}"#),
        ("'{1,2}'::int[]", "{1,2}"),
        ("'10.0.0.1'::inet", "10.0.0.1"),
        ("'10.0.0.0/8'::cidr", "10.0.0.0/8"),
        ("'08:00:2b:01:02:03'::macaddr", "08:00:2b:01:02:03"),
        ("'101'::bit(3)", "101"),
        ("'1'::oid", "1"),
        ("'abc'::name", "abc"),
    ];
    let script = cases.map(|(value, expected)| {
        sql(&format!("SELECT * FROM (VALUES ({value})) v(a)")).returns(&[expected])
    });

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2558.
#[test]
fn should_find_a_type_with_capitals_when_a_table_is_altered() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TYPE "Role" AS ENUM ('USER', 'ADMIN')"#,
        "CREATE TABLE q6 (id INT PRIMARY KEY)",
        "CREATE TABLE q7 (id INT PRIMARY KEY, r TEXT)",
        "INSERT INTO q7 VALUES (1, 'ADMIN')",
    ]);
    let script = [
        sql(r#"ALTER TABLE q6 ADD COLUMN r "Role" DEFAULT 'USER'"#).completes("ALTER TABLE"),
        sql("INSERT INTO q6 VALUES (1)").completes("INSERT 0 1"),
        sql("SELECT r FROM q6").returns(&["USER"]),
        sql(r#"ALTER TABLE q7 ALTER COLUMN r TYPE "Role" USING r::"Role""#)
            .completes("ALTER TABLE"),
        sql("SELECT r FROM q7").returns(&["ADMIN"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2558.
#[test]
fn should_keep_types_that_differ_only_in_case_apart() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(r#"CREATE TYPE "Kind" AS ENUM ('USER')"#).completes("CREATE TYPE"),
        sql("CREATE TYPE kind AS ENUM ('low')").completes("CREATE TYPE"),
        sql(r#"SELECT 'low'::kind, 'USER'::"Kind""#).returns(&["low|USER"]),
        sql("SELECT 'USER'::kind").fails("22P02"),
        sql(r#"SELECT 'low'::"Kind""#).fails("22P02"),
        sql("CREATE TYPE lrole AS ENUM ('U', 'A')").completes("CREATE TYPE"),
        sql(r#"SELECT 'U'::"public"."lrole""#).returns(&["U"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2609.
#[test]
fn should_store_a_special_double_precision_value_sent_as_a_parameter() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE f (i INT PRIMARY KEY, x DOUBLE PRECISION)"]);
    let script = [
        sql("INSERT INTO f VALUES (1, $1)")
            .bind(&["NaN"])
            .completes("INSERT 0 1"),
        sql("INSERT INTO f VALUES (2, $1)")
            .declare(&[701])
            .bind_binary(&[&f64::INFINITY.to_be_bytes()])
            .completes("INSERT 0 1"),
        sql("INSERT INTO f VALUES (3, $1)")
            .declare(&[701])
            .bind_binary(&[&f64::NEG_INFINITY.to_be_bytes()])
            .completes("INSERT 0 1"),
        sql("SELECT i, x FROM f ORDER BY i").returns(&["1|NaN", "2|Infinity", "3|-Infinity"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2609.
#[test]
fn should_order_special_double_precision_values_in_min_or_max() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE f (i INT PRIMARY KEY, x DOUBLE PRECISION)"]);
    let script = [
        sql("INSERT INTO f VALUES (4, 'NaN'), (5, '-Infinity'), (6, 1.5), (7, 'Infinity')")
            .completes("INSERT 0 4"),
        sql("SELECT min(x), max(x), sum(x) FROM f").returns(&["-Infinity|NaN|NaN"]),
        sql("SELECT min(x), max(x) FROM f WHERE i <> 4").returns(&["-Infinity|Infinity"]),
        sql("CREATE INDEX fx ON f (x)").completes("CREATE INDEX"),
        sql("SELECT min(x), max(x) FROM f").returns(&["-Infinity|NaN"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2609.
#[test]
fn should_still_refuse_a_vector_component_that_is_not_finite() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE EXTENSION IF NOT EXISTS vector",
        "CREATE TABLE v (i INT PRIMARY KEY, e VECTOR(2))",
    ]);
    let script = [
        sql("INSERT INTO v VALUES (1, '[NaN,1]')")
            .fails("22000")
            .or_fails("22P02"),
        sql("INSERT INTO v VALUES (2, '[Infinity,1]')")
            .fails("22000")
            .or_fails("22P02"),
        sql("SELECT count(*) FROM v").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
