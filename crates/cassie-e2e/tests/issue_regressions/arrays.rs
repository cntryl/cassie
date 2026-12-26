//! Open issues about arrays: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2185.
#[test]
fn should_store_nan_with_infinity_in_float_arrays() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE f (id INT PRIMARY KEY, a FLOAT[], r REAL[])"]);
    let script = [
        sql("INSERT INTO f (id, a) VALUES (1, '{NaN,Infinity,1}')").completes("INSERT 0 1"),
        sql("INSERT INTO f (id, r) VALUES (2, '{-Infinity}')").completes("INSERT 0 1"),
        sql("INSERT INTO f (id, a) VALUES (3, ARRAY['NaN'::float8])").completes("INSERT 0 1"),
        sql("INSERT INTO f (id, r) VALUES (4, ARRAY['NaN'::real, 'Infinity'::real])")
            .completes("INSERT 0 1"),
        sql("SELECT * FROM f ORDER BY id").returns(&[
            "1|{NaN,Infinity,1}|NULL",
            "2|NULL|{-Infinity}",
            "3|{NaN}|NULL",
            "4|NULL|{NaN,Infinity}",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2253.
#[test]
fn should_store_decimal_elements_in_a_float_array_column() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE fa (f FLOAT[])"]);
    let script = [
        sql("INSERT INTO fa VALUES (ARRAY[1.5])").completes("INSERT 0 1"),
        sql("SELECT f FROM fa").returns(&["{1.5}"]),
        sql("UPDATE fa SET f = ARRAY[2.5]").completes("UPDATE 1"),
        sql("SELECT f FROM fa").returns(&["{2.5}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2260.
#[test]
fn should_match_a_boolean_column_with_any_over_an_array_literal() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE b (id INT, v BOOLEAN)",
        "INSERT INTO b VALUES (1, true), (2, false)",
    ]);
    let statement = sql("SELECT id FROM b WHERE v = ANY ('{t}')").returns(&["1"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2261.
#[test]
fn should_append_other_integer_types_to_an_int_array() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT ARRAY[1,2] || 3::bigint").returns(&["{1,2,3}"]),
        sql("SELECT ARRAY[1,2] || 3::smallint").returns(&["{1,2,3}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2276.
#[test]
fn should_resolve_an_array_of_both_timestamp_types() {
    // Arrange
    let mut database = Database::with(&["SET TIME ZONE 'UTC'"]);
    let statement = sql("SELECT ARRAY[TIMESTAMP '2024-01-01', TIMESTAMPTZ '2024-01-01 00:00+00']")
        .returns(&[r#"{"2024-01-01 00:00:00+00","2024-01-01 00:00:00+00"}"#]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2285.
#[test]
fn should_refuse_array_position_with_a_value_of_another_type() {
    // Arrange
    let mut database = Database::with(&[]);
    let statement = sql("SELECT array_position(ARRAY[2.0, 3.0], '2.000'::text)").fails("42883");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2431.
#[test]
fn should_convert_an_array_for_a_column_of_another_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE fa (f FLOAT8[], i INT[])",
        "INSERT INTO fa (f) VALUES (ARRAY[1.5::float8, 2.5, -0.5])",
        "CREATE TABLE z (a TIMESTAMP(3)[], e INT)",
        "INSERT INTO z VALUES (ARRAY['2026-01-02 03:04:05.678'::timestamp], 5)",
        "CREATE TABLE tx (s TEXT, t TEXT)",
        "INSERT INTO tx VALUES ('x', 'y')",
    ]);
    let script = [
        sql("UPDATE fa SET i = f RETURNING i").returns(&["{2,2,0}"]),
        sql("UPDATE tx SET (s, t) = (SELECT a, e FROM z) RETURNING *")
            .returns(&[r#"{"2026-01-02 03:04:05.678"}|5"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2448.
#[test]
fn should_keep_a_literal_whole_beside_a_column_with_a_length() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (id INT, code VARCHAR(3), p NUMERIC(6,2), ch CHAR(4), t TEXT)",
        "INSERT INTO s VALUES (1, 'abc', 12.34, 'ab', 'long text')",
    ]);
    let script = [
        sql("SELECT ARRAY[code, 'long text'], ARRAY[p, '1.23456'], ARRAY['xyz123', ch] FROM s")
            .returns(&[r#"{abc,"long text"}|{12.34,1.23456}|{xyz123,"ab  "}"#]),
        sql("SELECT count(*) FROM s WHERE t = ANY(ARRAY[code, 'long text'])").returns(&["1"]),
        sql("DELETE FROM s WHERE t <> ALL(ARRAY[code, 'long text'])").completes("DELETE 0"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2450.
#[test]
fn should_compare_a_whole_array_with_in() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (a INT[], t TEXT[])",
        "INSERT INTO e VALUES ('{1,2}', '{x}')",
    ]);
    let script = [
        sql("SELECT count(*) FROM e WHERE a IN (a)").returns(&["1"]),
        sql("SELECT count(*) FROM e WHERE a IN ('{1,2}')").returns(&["1"]),
        sql("SELECT count(*) FROM e WHERE a IN (ARRAY[1,2])").returns(&["1"]),
        sql("SELECT count(*) FROM e WHERE t IN (t, '{y}')").returns(&["1"]),
        sql("SELECT count(*) FROM e WHERE a NOT IN (ARRAY[3])").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2458.
#[test]
fn should_compare_distant_dates_inside_arrays_by_their_value() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (d DATE[])",
        "INSERT INTO t VALUES ('{10001-01-01}')",
    ]);
    let script = [
        sql("SELECT d > ARRAY['2020-01-01'::date], '2020-01-01' < ANY(d) FROM t").returns(&["t|t"]),
        sql("SELECT d > '{9999-12-31}', d = '{10001-01-01}', d < '{10002-01-01}' FROM t")
            .returns(&["t|t|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2480.
#[test]
fn should_write_timestamps_in_array_to_string_as_postgresql_does() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ca (ts TIMESTAMP[])",
        "INSERT INTO ca VALUES ('{2026-01-02 03:04:05.123}')",
    ]);
    let statement =
        sql("SELECT array_to_string(ts, ',') FROM ca").returns(&["2026-01-02 03:04:05.123"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2491.
#[test]
fn should_calculate_with_a_date_or_timestamp_taken_from_an_array() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ar (id INT PRIMARY KEY, d DATE[], ts TIMESTAMP[], n NUMERIC[])",
        "INSERT INTO ar VALUES (1, '{2024-01-01,2024-03-01}', '{2024-01-01 10:00}', '{1.5}')",
    ]);
    let script = [
        sql("SELECT d[1] + 1 FROM ar").returns(&["2024-01-02"]),
        sql("SELECT d[2] - d[1] FROM ar").returns(&["60"]),
        sql("SELECT id FROM ar WHERE d[1] + 1 = date '2024-01-02'").returns(&["1"]),
        sql("SELECT max(d[1]) + 1 FROM ar").returns(&["2024-01-02"]),
        sql("SELECT x + 1 FROM ar, unnest(ar.d) x").returns(&["2024-01-02", "2024-03-02"]),
        sql("SELECT ts[1] + interval '1 day' FROM ar").returns(&["2024-01-02 10:00:00"]),
        sql("SELECT (array_agg(d[1]))[1] + 1 FROM ar").returns(&["2024-01-02"]),
        sql("UPDATE ar SET n = array[d[1] + 1 - date '2024-01-01'] RETURNING n").returns(&["{1}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2494.
#[test]
fn should_match_arrays_in_a_simple_case() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ty (id INT PRIMARY KEY, ai INT[])",
        "INSERT INTO ty VALUES (1, '{1,2}')",
    ]);
    let script = [
        sql("SELECT CASE ai WHEN ai THEN 1 ELSE 0 END FROM ty").returns(&["1"]),
        sql("SELECT CASE ai WHEN array[1,2] THEN 1 ELSE 0 END FROM ty").returns(&["1"]),
        sql("SELECT CASE ai WHEN '{1,2}' THEN 1 ELSE 0 END FROM ty").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2579.
#[test]
fn should_read_a_quoted_array_beside_an_array_operator() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, tags TEXT[], n INT[])",
        "INSERT INTO ev VALUES (1, '{p,q}', '{1,2}'), (2, '{}', '{}')",
    ]);
    let script = [
        sql("SELECT id FROM ev WHERE tags @> '{q}'").returns(&["1"]),
        sql("SELECT id FROM ev WHERE tags && '{q}'").returns(&["1"]),
        sql("SELECT id FROM ev WHERE tags <@ '{p,q,r}' ORDER BY id").returns(&["1", "2"]),
        sql("SELECT id FROM ev WHERE n @> '{1}'").returns(&["1"]),
        sql("DELETE FROM ev WHERE tags @> '{q}'").completes("DELETE 1"),
        sql("SELECT id FROM ev ORDER BY id").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2579.
#[test]
fn should_type_the_element_parameter_of_array_append() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, tags TEXT[])",
        "INSERT INTO ev VALUES (1, '{p,q}')",
    ]);
    let script = [
        sql("UPDATE ev SET tags = array_append(tags, $1) WHERE id = 1")
            .bind(&["r"])
            .parameter_types(&[25])
            .completes("UPDATE 1"),
        sql("SELECT tags FROM ev").returns(&["{p,q,r}"]),
        sql("UPDATE ev SET tags = array_prepend($1, tags) WHERE id = 1")
            .bind(&["a"])
            .parameter_types(&[25])
            .completes("UPDATE 1"),
        sql("SELECT tags FROM ev").returns(&["{a,p,q,r}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2587.
#[test]
fn should_read_an_array_element_by_a_quoted_number() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE q (id INT PRIMARY KEY, ar INT[])",
        "INSERT INTO q VALUES (1, '{10,20,30}'), (2, '{40}')",
    ]);
    let script = [
        sql("SELECT id, ar['1'] AS x FROM q ORDER BY id").returns(&["1|10", "2|40"]),
        sql("SELECT id FROM q WHERE ar['1'] = 10").returns(&["1"]),
        sql("SELECT (ARRAY[7,8])['2']").returns(&["8"]),
        sql("SELECT ar['1':'2'] FROM q ORDER BY id").returns(&["{10,20}", "{40}"]),
        sql("SELECT ar['x'] FROM q").fails("22P02"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2587.
#[test]
fn should_write_an_array_element_by_a_quoted_number() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE q (id INT PRIMARY KEY, ar INT[])",
        "INSERT INTO q VALUES (1, '{10,20,30}'), (2, '{40}')",
    ]);
    let script = [
        sql("UPDATE q SET ar['1'] = 99 WHERE id = 1").completes("UPDATE 1"),
        sql("DELETE FROM q WHERE ar['1'] IS NULL").completes("DELETE 0"),
        sql("SELECT id, ar FROM q ORDER BY id").returns(&["1|{99,20,30}", "2|{40}"]),
        sql("DELETE FROM q WHERE ar['1'] = 99").completes("DELETE 1"),
        sql("SELECT id, ar FROM q ORDER BY id").returns(&["2|{40}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2587.
#[test]
fn should_compare_literal_arrays_across_where_update_delete() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE literals (id INT PRIMARY KEY, a INT[])",
        "INSERT INTO literals VALUES (1, ARRAY[1, 2]), (2, ARRAY[3, 4])",
    ]);
    let script = [
        sql("SELECT id FROM literals WHERE a['1'] = (ARRAY[1, 2])['1']").returns(&["1"]),
        sql(
            "UPDATE literals SET a = ARRAY[(ARRAY[5, 6])['1'], (ARRAY[5, 6])['2']] \
           WHERE a = ARRAY[1, 2]",
        )
        .completes("UPDATE 1"),
        sql("DELETE FROM literals WHERE a = ARRAY[(ARRAY[5, 6])['1'], (ARRAY[5, 6])['2']]")
            .completes("DELETE 1"),
        sql("SELECT id, a FROM literals ORDER BY id").returns(&["2|{3,4}"]),
        sql("UPDATE literals SET a = ARRAY[(ARRAY[5, 6])['x']] WHERE id = 2").fails("22P02"),
        sql("SELECT id, a FROM literals ORDER BY id").returns(&["2|{3,4}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
