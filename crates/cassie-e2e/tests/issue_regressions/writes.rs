//! Open issues about writes: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2194.
#[test]
fn should_read_the_updated_row_two_subquery_levels_down() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "INSERT INTO held VALUES (1, 10), (2, 20)",
        "INSERT INTO src VALUES (1, 100), (2, 200)",
    ]);
    let script = [
        sql(
            "UPDATE held SET (v) = (SELECT s.v FROM src s WHERE s.id = (SELECT max(x.id) FROM \
             src x WHERE x.id = held.id))",
        )
        .completes("UPDATE 2"),
        sql("SELECT * FROM held ORDER BY id").returns(&["1|100", "2|200"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2242.
#[test]
fn should_accept_an_insert_with_fewer_values_than_columns() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE f (a INT, b INT DEFAULT 4, c TEXT)"]);
    let script = [
        sql("INSERT INTO f VALUES (1)").completes("INSERT 0 1"),
        sql("INSERT INTO f SELECT 2").completes("INSERT 0 1"),
        sql("INSERT INTO f VALUES (1, 2, 'x', 4)").fails("42601"),
        sql("SELECT a, b, c FROM f ORDER BY a").returns(&["1|4|NULL", "2|4|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2248.
#[test]
fn should_store_a_number_or_boolean_in_a_text_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE lg (n TEXT, v VARCHAR(10), s INT)",
        "INSERT INTO lg VALUES ('a', 'b', 1)",
    ]);
    let script = [
        sql("INSERT INTO lg (n) VALUES (5)").completes("INSERT 0 1"),
        sql("INSERT INTO lg (n) VALUES (true)").completes("INSERT 0 1"),
        sql("INSERT INTO lg (n) SELECT s FROM lg WHERE s = 1").completes("INSERT 0 1"),
        sql("UPDATE lg SET v = s + 1 WHERE s = 1").completes("UPDATE 1"),
        sql("SELECT n, v FROM lg ORDER BY n").returns(&["1|NULL", "5|NULL", "a|2", "true|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2251.
#[test]
fn should_run_a_volatile_subquery_of_a_delete_once() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
        "INSERT INTO held VALUES (1, 0), (2, 0), (3, 0), (4, 0)",
        "CREATE SEQUENCE q",
    ]);
    let script = [
        sql("DELETE FROM held WHERE id = (SELECT nextval('q'))").completes("DELETE 1"),
        sql("SELECT currval('q')").returns(&["1"]),
        sql("SELECT id FROM held ORDER BY id").returns(&["2", "3", "4"]),
        sql("UPDATE held SET v = 1 WHERE id = (SELECT nextval('q'))").completes("UPDATE 1"),
        sql("SELECT id, v FROM held ORDER BY id").returns(&["2|1", "3|0", "4|0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2266.
#[test]
fn should_store_a_text_literal_in_an_oid_column() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE o (v OID)"]);
    let script = [
        sql("INSERT INTO o VALUES ('1')").completes("INSERT 0 1"),
        sql("SELECT v FROM o").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2302.
#[test]
fn should_store_a_quoted_literal_from_select_in_a_number_column() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT, n INT)"]);
    let script = [
        sql("INSERT INTO t (id) SELECT '5'").completes("INSERT 0 1"),
        sql(
            "MERGE INTO t USING (SELECT 9 AS k) s ON s.k = t.id WHEN NOT MATCHED THEN INSERT \
             (id, n) VALUES (s.k, '9')",
        )
        .completes("MERGE 1"),
        sql("SELECT id, n FROM t ORDER BY id").returns(&["5|NULL", "9|9"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2302.
#[test]
fn should_map_a_literal_after_a_wildcard_to_its_target_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE source (id INT, n INT)",
        "INSERT INTO source VALUES (1, 2)",
        "CREATE TABLE target (id INT, n INT, x INT)",
    ]);
    let script = [
        sql("INSERT INTO target SELECT *, '9' FROM source").completes("INSERT 0 1"),
        sql("SELECT id, n, x FROM target").returns(&["1|2|9"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2324.
#[test]
fn should_refuse_a_null_without_a_type_for_a_number_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
    ]);
    let script = [
        sql("UPDATE t SET n = q.n FROM (SELECT 1 AS id, NULL AS n) q WHERE t.id = q.id")
            .fails("42804"),
        sql("UPDATE t SET n = q.n FROM (VALUES (2, NULL)) q(id, n) WHERE t.id = q.id")
            .fails("42804"),
        sql("INSERT INTO t SELECT 9, n FROM (SELECT NULL AS n) q").fails("42804"),
        sql("SELECT id, n FROM t ORDER BY id").returns(&["1|1", "2|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2340.
#[test]
fn should_round_a_calculated_float_for_an_integer_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT, f DOUBLE PRECISION, r REAL)",
        "INSERT INTO t VALUES (1, 3, 2.5, 3.5)",
    ]);
    let script = [
        sql("UPDATE t SET n = f").completes("UPDATE 1"),
        sql("SELECT n FROM t").returns(&["2"]),
        sql("UPDATE t SET n = r").completes("UPDATE 1"),
        sql("SELECT n FROM t").returns(&["4"]),
        sql("UPDATE t SET n = (SELECT avg(f) FROM t)").completes("UPDATE 1"),
        sql("INSERT INTO t (id, n) SELECT 2, avg(f) FROM t").completes("INSERT 0 1"),
        sql("INSERT INTO t (id, n) VALUES (3, 2.5::float8)").completes("INSERT 0 1"),
        sql("INSERT INTO t (id, n) VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET n = t.f")
            .completes("INSERT 0 1"),
        sql("SELECT id, n FROM t ORDER BY id").returns(&["1|2", "2|2", "3|2"]),
        sql("INSERT INTO t (id, n) VALUES (4, 1e12::float8)").fails("22003"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2364.
#[test]
fn should_refuse_a_text_value_for_a_number_column_when_it_is_null() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, n INT, x TEXT)",
        "INSERT INTO t VALUES (1, 1, NULL), (2, 2, '7')",
    ]);
    let script = [
        sql("UPDATE t SET n = x WHERE id = 1").fails("42804"),
        sql("INSERT INTO t (id, n) SELECT DISTINCT 9, NULL").fails("42804"),
        sql("INSERT INTO t (id, n) SELECT 8, NULL UNION ALL SELECT 8, NULL").fails("42804"),
        sql("SELECT id, n FROM t ORDER BY id").returns(&["1|1", "2|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2366.
#[test]
fn should_read_a_source_of_constants_in_an_update() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT, n INT)",
        "INSERT INTO held VALUES (1, 1)",
    ]);
    let script = [
        sql(r#"UPDATE held SET n = 3 FROM (SELECT 1 AS a, 'x' AS "B") q RETURNING q.a, q."B""#)
            .returns(&["1|x"]),
        sql("UPDATE held SET n = 4 FROM (SELECT 1), (SELECT 2)").completes("UPDATE 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2423.
#[test]
fn should_store_values_in_a_text_column_as_postgresql_writes_them() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (ts TIMESTAMP, d DATE, ip INET, ats TIMESTAMP[], j JSON)",
        "INSERT INTO s VALUES ('2026-01-02 03:04:05', '2026-01-02', '10.0.0.1', \
         ARRAY['2026-01-02 03:04:05'::timestamp], '{\"b\": 1, \"a\":2}')",
        "CREATE TABLE w (id INT, c TEXT)",
    ]);
    let script = [
        sql("INSERT INTO w SELECT 2, ats[1] FROM s").completes("INSERT 0 1"),
        sql("INSERT INTO w SELECT 3, ip FROM s").completes("INSERT 0 1"),
        sql("INSERT INTO w SELECT 4, coalesce(d, ts) FROM s").completes("INSERT 0 1"),
        sql("INSERT INTO w SELECT 5, j FROM s").completes("INSERT 0 1"),
        sql("SELECT id, c FROM w ORDER BY id").returns(&[
            "2|2026-01-02 03:04:05",
            "3|10.0.0.1/32",
            "4|2026-01-02 00:00:00",
            r#"5|{"b": 1, "a":2}"#,
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2507.
#[test]
fn should_refuse_to_update_a_generated_identity_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, a INT)",
        "INSERT INTO t (a) VALUES (1), (2)",
    ]);
    let script = [
        sql("UPDATE t SET id = 12 WHERE a = 1").fails("428C9"),
        sql("UPDATE t SET (id, a) = (SELECT 4, 5) WHERE false").fails("428C9"),
        sql("INSERT INTO t (a) VALUES (3) ON CONFLICT (id) DO UPDATE SET id = 99").fails("428C9"),
        sql(
            "MERGE INTO t USING (SELECT 1 AS x) s ON t.a = s.x WHEN MATCHED THEN UPDATE SET id \
             = 77",
        )
        .fails("428C9"),
        sql("SELECT id, a FROM t ORDER BY a").returns(&["1|1", "2|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2507.
#[test]
fn should_update_each_identity_column_using_its_generation_rule() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT GENERATED ALWAYS AS IDENTITY, b INT GENERATED BY DEFAULT AS IDENTITY)",
        "INSERT INTO t DEFAULT VALUES",
    ]);
    let script = [
        sql("UPDATE t SET id = DEFAULT, b = 20").completes("UPDATE 1"),
        sql("SELECT id, b FROM t").returns(&["2|20"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2611.
#[test]
fn should_refuse_to_store_a_number_in_a_column_of_another_kind() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, ti TIME, iv INTERVAL, j JSONB, js JSON)",
        "INSERT INTO t (id, a) VALUES (1, 1)",
    ]);
    let script = [
        sql("INSERT INTO t (id, ti) VALUES (11, 123456.789)").fails("42804"),
        sql("INSERT INTO t (id, iv) VALUES (12, 90)").fails("42804"),
        sql("INSERT INTO t (id, j) VALUES (13, 7)").fails("42804"),
        sql("INSERT INTO t (id, js) VALUES (14, 7)").fails("42804"),
        sql("UPDATE t SET j = a WHERE id = 1").fails("42804"),
        sql("INSERT INTO t (id, iv) SELECT 15, a FROM t WHERE id = 1").fails("42804"),
        sql("SELECT count(*) FROM t").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2611.
#[test]
fn should_refuse_to_store_text_in_a_column_of_another_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT, s TEXT, iv INTERVAL, m NUMERIC, r REAL, j \
         JSONB, js JSON)",
        "INSERT INTO t (id, s) VALUES (1, '12')",
    ]);
    let script = [
        sql("INSERT INTO t (id, m) VALUES (14, '12'::text)").fails("42804"),
        sql("INSERT INTO t (id, r) VALUES (15, '12'::text)").fails("42804"),
        sql("INSERT INTO t (id, iv) VALUES (16, '12'::text)").fails("42804"),
        sql("INSERT INTO t (id, j) VALUES (17, '12'::text)").fails("42804"),
        sql("INSERT INTO t (id, js) VALUES (18, '12'::text)").fails("42804"),
        sql("INSERT INTO t (id, a) VALUES (19, 'x'::text)").fails("42804"),
        sql("UPDATE t SET m = s WHERE id = 1").fails("42804"),
        sql("SELECT count(*) FROM t WHERE m IS NULL").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2611.
#[test]
fn should_refuse_to_store_other_types_in_a_jsonb_column() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, j JSONB)"]);
    let script = [
        sql("INSERT INTO t VALUES (1, date '2024-01-01')").fails("42804"),
        sql("INSERT INTO t VALUES (2, '00000000-0000-0000-0000-00000000000a'::uuid)")
            .fails("42804"),
        sql("INSERT INTO t VALUES (3, true)").fails("42804"),
        sql("INSERT INTO t VALUES (4, ARRAY[1,2])").fails("42804"),
        sql("INSERT INTO t VALUES (5, time '10:00')").fails("42804"),
        sql("SELECT count(*) FROM t").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
