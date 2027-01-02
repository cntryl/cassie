//! Open issues about writes: each test shows the right answers.

use crate::support_sql_script::{on, sql, Database};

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

/// Refs #2194.
#[test]
fn should_read_the_updated_row_two_levels_down_for_two_columns_as_well_as_an_upsert() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v INT, w INT)",
        "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
        "INSERT INTO held VALUES (1, 10, 0), (2, 20, 0)",
        "INSERT INTO src VALUES (1, 100), (2, 200)",
    ]);
    let script = [
        sql(
            "UPDATE held SET (v, w) = (SELECT s.v, s.v + 1 FROM src s WHERE s.id = (SELECT \
             max(x.id) FROM src x WHERE x.id = held.id))",
        )
        .completes("UPDATE 2"),
        sql("SELECT * FROM held ORDER BY id").returns(&["1|100|101", "2|200|201"]),
        sql("UPDATE held SET v = 0, w = 0").completes("UPDATE 2"),
        sql(
            "INSERT INTO held VALUES (1, 0, 0), (2, 0, 0) ON CONFLICT (id) DO UPDATE SET (v) = \
             (SELECT s.v FROM src s WHERE s.id = (SELECT max(x.id) FROM src x WHERE x.id = \
             held.id))",
        )
        .completes("INSERT 0 2"),
        sql("SELECT * FROM held ORDER BY id").returns(&["1|100|0", "2|200|0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2364.
#[test]
fn should_refuse_a_text_value_for_a_number_column_in_merge_as_well_as_with_a_parameter() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, n INT, x TEXT)",
        "INSERT INTO t VALUES (1, 1, NULL), (2, 2, '7')",
    ]);
    let script = [
        sql(
            "MERGE INTO t USING (SELECT 1 AS id) s ON t.id = s.id WHEN MATCHED THEN UPDATE SET \
             n = t.x",
        )
        .fails("42804"),
        sql(
            "MERGE INTO t USING (SELECT 9 AS id, NULL::text AS x) s ON t.id = s.id WHEN NOT \
             MATCHED THEN INSERT (id, n) VALUES (s.id, s.x)",
        )
        .fails("42804"),
        sql("UPDATE t SET n = $1 WHERE id = 1")
            .declare(&[25])
            .bind(&["5"])
            .fails("42804"),
        sql("UPDATE t SET n = NULL::text WHERE id = 1").fails("42804"),
        sql("SELECT id, n FROM t ORDER BY id").returns(&["1|1", "2|2"]),
        sql("UPDATE t SET n = NULL WHERE id = 1").completes("UPDATE 1"),
        sql("UPDATE t SET n = NULL::int WHERE id = 2").completes("UPDATE 1"),
        sql("SELECT id, n FROM t ORDER BY id").returns(&["1|NULL", "2|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2366.
#[test]
fn should_read_a_source_of_constants_in_a_delete_as_well_as_a_merge() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT, n INT)",
        "INSERT INTO held VALUES (1, 1), (2, 2), (3, 3)",
    ]);
    let script = [
        sql(
            r#"DELETE FROM held USING (SELECT 1 AS a, 'x' AS "B") q WHERE held.id = q.a
               RETURNING q.a, q."B""#,
        )
        .returns(&["1|x"]),
        sql(
            r#"MERGE INTO held USING (SELECT 2 AS a, 'x' AS "B") q ON held.id = q.a
               WHEN MATCHED THEN UPDATE SET n = 8 RETURNING q.a, q."B", held.n"#,
        )
        .returns(&["2|x|8"]),
        sql("DELETE FROM held USING (SELECT 1), (SELECT 2) WHERE held.id = 3")
            .completes("DELETE 1"),
        sql("SELECT id, n FROM held").returns(&["2|8"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2423.
#[test]
fn should_store_text_as_postgresql_writes_it_through_every_form_of_write() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (ts TIMESTAMP, d DATE, ip INET, ats TIMESTAMP[], j JSON)",
        "INSERT INTO s VALUES ('2026-01-02 03:04:05', '2026-01-02', '10.0.0.1', \
         ARRAY['2026-01-02 03:04:05'::timestamp], '{\"b\": 1, \"a\":2}')",
        "CREATE TABLE w (id INT PRIMARY KEY, a TEXT, i TEXT, c VARCHAR, j TEXT)",
        "INSERT INTO w (id) VALUES (1), (2), (3)",
    ]);
    let stored = |id: u8| {
        format!(r#"{id}|2026-01-02 03:04:05|10.0.0.1/32|2026-01-02 00:00:00|{{"b": 1, "a":2}}"#)
    };
    let rows = [stored(1), stored(2), stored(3)];
    let script = [
        sql("UPDATE w SET a = ats[1], i = ip, c = coalesce(d, ts), j = s.j FROM s WHERE id = 1")
            .completes("UPDATE 1"),
        sql(
            "MERGE INTO w USING s ON w.id = 2 WHEN MATCHED THEN UPDATE SET a = ats[1], i = ip, \
             c = coalesce(d, ts), j = s.j",
        )
        .completes("MERGE 1"),
        sql(
            "INSERT INTO w (id) VALUES (3) ON CONFLICT (id) DO UPDATE SET a = (SELECT ats[1] \
             FROM s), i = (SELECT ip FROM s), c = (SELECT coalesce(d, ts) FROM s), j = (SELECT \
             j FROM s)",
        )
        .completes("INSERT 0 1"),
        sql("SELECT * FROM w ORDER BY id").returns(&rows.each_ref().map(String::as_str)),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2611. Each pair here is an assignment or implicit cast of `pg_cast`, or
/// the text form that every type may be assigned to.
#[test]
fn should_keep_storing_values_that_have_an_assignment_cast() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE c (id INT, si SMALLINT, i INT, bi BIGINT, r REAL, f DOUBLE PRECISION, n \
         NUMERIC, t TEXT, vc VARCHAR(40), d DATE, ti TIME, ts TIMESTAMP, tz TIMESTAMPTZ, iv \
         INTERVAL, js JSON, jb JSONB)",
    ]);
    let script = [
        sql(
            "INSERT INTO c (id, i, bi, n, r, f, si) VALUES (1, 7::smallint, 7::int, \
             7::bigint, 7::numeric, 7::real, 7::bigint)",
        )
        .completes("INSERT 0 1"),
        sql("INSERT INTO c (id, t, vc) VALUES (2, 'a'::varchar, 'b'::text)")
            .completes("INSERT 0 1"),
        sql(
            "INSERT INTO c (id, ts, tz, iv, ti) VALUES (3, date '2024-01-02', timestamp \
             '2024-01-02 03:04:05', time '01:02:03', timestamp '2024-01-02 03:04:05')",
        )
        .completes("INSERT 0 1"),
        sql("INSERT INTO c (id, d, t) VALUES (4, timestamp '2024-01-02 03:04:05', 7)")
            .completes("INSERT 0 1"),
        sql("INSERT INTO c (id, t, vc) VALUES (5, date '2024-01-02', true)")
            .completes("INSERT 0 1"),
        sql(
            "INSERT INTO c (id, js, jb, ti) VALUES (6, '{\"a\": 1}'::jsonb, '[1]'::json, \
             interval '01:00:00')",
        )
        .completes("INSERT 0 1"),
        sql("SELECT i, bi, n, si FROM c WHERE id = 1").returns(&["7|7|7|7"]),
        sql("SELECT t, vc FROM c WHERE id IN (2, 4, 5) ORDER BY id").returns(&[
            "a|b",
            "7|NULL",
            "2024-01-02|true",
        ]),
        sql("SELECT ti, iv FROM c WHERE id = 3").returns(&["03:04:05|01:02:03"]),
        sql("SELECT ti FROM c WHERE id = 6").returns(&["01:00:00"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2611.
#[test]
fn should_read_untyped_literals_as_well_as_parameters_as_the_column_type() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE c (id INT, ti TIME, iv INTERVAL, jb JSONB, n NUMERIC)"]);
    let script = [
        sql("INSERT INTO c VALUES (1, '10:00', '90', '7', '12')").completes("INSERT 0 1"),
        sql("INSERT INTO c VALUES (2, $1, $2, $3, $4)")
            .bind(&["10:00", "90", "7", "12"])
            .completes("INSERT 0 1"),
        sql("SELECT * FROM c ORDER BY id")
            .returns(&["1|10:00:00|00:01:30|7|12", "2|10:00:00|00:01:30|7|12"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

const PROCEDURE: [&str; 2] = [
    "CREATE TABLE a (id INT, v NUMERIC)",
    r#"CREATE PROCEDURE z1 (n NUMERIC) AS "INSERT INTO a VALUES (1, $1)""#,
];

/// Refs #2362.
#[test]
fn should_commit_a_call_with_its_transaction() {
    // Arrange
    let mut database = Database::with(&PROCEDURE);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("CALL z1(6.25)").completes("CALL"),
        on("b", "SELECT v FROM a").returns_nothing(),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT v FROM a").returns(&["6.25"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2362.
#[test]
fn should_roll_a_call_back_with_its_transaction_as_well_as_savepoints() {
    // Arrange
    let mut database = Database::with(&PROCEDURE);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO a VALUES (0, 0)").completes("INSERT 0 1"),
        sql("CALL z1(1)").completes("CALL"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT count(*) FROM a").returns(&["0"]),
        sql("BEGIN").completes("BEGIN"),
        sql("CALL z1(1)").completes("CALL"),
        sql("SAVEPOINT s").completes("SAVEPOINT"),
        sql("CALL z1(2)").completes("CALL"),
        sql("ROLLBACK TO s").completes("ROLLBACK"),
        sql("CALL z1(3)").completes("CALL"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT v FROM a ORDER BY v").returns(&["1", "3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2362.
#[test]
fn should_check_the_statement_of_a_call_as_its_transaction_allows() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY, v INT)",
        "INSERT INTO a VALUES (1, 10)",
        "CREATE PROCEDURE up(x INT) LANGUAGE SQL AS $$ UPDATE a SET v = v + x $$",
        "CREATE PROCEDURE nest(x INT) LANGUAGE SQL AS $$ CALL up(x) $$",
        "CREATE PROCEDURE made() LANGUAGE SQL AS $$ CREATE TABLE m (i INT) $$",
    ]);
    let script = [
        sql("BEGIN READ ONLY").completes("BEGIN"),
        sql("CALL up(1)").fails("25006"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("BEGIN ISOLATION LEVEL REPEATABLE READ").completes("BEGIN"),
        sql("CALL nest(5)").completes("CALL"),
        sql("SELECT v FROM a").returns(&["15"]),
        sql("CALL made()").completes("CALL"),
        sql("SELECT count(*) FROM m").returns(&["0"]),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT v FROM a").returns(&["10"]),
        sql("SELECT count(*) FROM m").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2868.
#[test]
fn should_store_sql_null_from_a_row_subquery_in_a_json_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, j JSONB, n INT)",
        "CREATE TABLE needed (id INT PRIMARY KEY, j JSONB NOT NULL, n INT)",
        r#"INSERT INTO t VALUES (1, '{"a":1}', 1), (2, '{"a":1}', 1), (3, '{"a":1}', 1)"#,
        r#"INSERT INTO needed VALUES (1, '{"a":1}', 1)"#,
    ]);
    let script = [
        sql("UPDATE t SET (j, n) = (SELECT NULL::jsonb, 2) WHERE id = 1").completes("UPDATE 1"),
        sql("MERGE INTO t USING (SELECT 2 AS id) s ON t.id = s.id \
             WHEN MATCHED THEN UPDATE SET (j, n) = (SELECT NULL::jsonb, 3)")
        .completes("MERGE 1"),
        sql("UPDATE t SET (j, n) = (SELECT 'null'::jsonb, 4) WHERE id = 3").completes("UPDATE 1"),
        sql("SELECT id, j IS NULL, j, n FROM t ORDER BY id").returns(&[
            "1|t|NULL|2",
            "2|t|NULL|3",
            "3|f|null|4",
        ]),
        sql("UPDATE needed SET (j, n) = (SELECT NULL::jsonb, 2)").fails("23502"),
        sql("SELECT n FROM needed").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
