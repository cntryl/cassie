//! JSON values in casts, column reads and writes.

use crate::support_sql_script::{sql, Database};

/// The text of a `json` column is a document, not a string, also in a table
/// without a `jsonb` or array column.
///
/// Refs #2305.
#[test]
fn should_read_the_text_of_a_json_column_as_a_document() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, j JSON)",
        r#"INSERT INTO t VALUES (1, '{"a":  1}'), (2, '"{}"'), (3, 'null'), (4, NULL)"#,
    ]);
    let script = [
        sql("SELECT j::jsonb, to_jsonb(j) FROM t ORDER BY id").returns(&[
            r#"{"a": 1}|{"a": 1}"#,
            r#""{}"|"{}""#,
            "null|null",
            "NULL|NULL",
        ]),
        sql("SELECT j #>> '{}' FROM t ORDER BY id").returns(&[
            r#"{"a":  1}"#,
            "{}",
            "NULL",
            "NULL",
        ]),
        sql("SELECT json_agg(j ORDER BY id) FROM t").returns(&[r#"[{"a":  1}, "{}", null, null]"#]),
        sql("SELECT x::jsonb FROM (SELECT j AS x, id FROM t) q WHERE id = 1")
            .returns(&[r#"{"a": 1}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// An outer row and `EXCLUDED` pass on their values without the types.
///
/// Refs #2305.
#[test]
fn should_read_a_json_column_of_an_outer_row_as_a_document() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a TEXT, j JSON)",
        r#"INSERT INTO t VALUES (1, 'x', '{"b": 1, "a": 2.50}')"#,
    ]);
    let script = [
        sql("SELECT (SELECT t.j ->> 'a') FROM t").returns(&["2.50"]),
        sql(
            r#"INSERT INTO t VALUES (1, 'y', '{"b": 1, "a": 3.50}') ON CONFLICT (id) DO UPDATE SET a = excluded.j ->> 'a' RETURNING a"#,
        )
        .returns(&["3.50"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2166.
#[test]
fn should_type_a_quoted_literal_beside_jsonb() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, jb JSONB, ia INT[])",
        "INSERT INTO t VALUES (1, NULL, NULL), (2, '[1]', '{1}')",
    ]);
    let script = [sql("SELECT coalesce(jb, '[]') || '[2]', pg_typeof(coalesce(jb, '[]') || '[2]') FROM t ORDER BY id").returns(&["[2]|jsonb", "[1, 2]|jsonb"]), sql("SELECT id FROM t WHERE coalesce(jb, '[]') || '[2]' = '[2]' ORDER BY id").returns(&["1"]), sql("SELECT (CASE WHEN id = 1 THEN '[]' ELSE jb END) || '[2]' FROM t ORDER BY id").returns(&["[2]", "[1, 2]"]), sql("UPDATE t SET jb = coalesce(jb, '[]') || '[2]', ia = coalesce(ia, '{}') || 3").completes("UPDATE 2"), sql("SELECT jb, ia FROM t ORDER BY id").returns(&["[2]|{3}", "[1, 2]|{1,3}"]), sql("INSERT INTO t VALUES (3, coalesce(NULL, '[]'::jsonb) || '[7]')").completes("INSERT 0 1"), sql(r#"UPDATE t SET jb = CASE WHEN id = 3 THEN '{"a": 1}' ELSE jb || '[9]' END"#).completes("UPDATE 3"), sql("SELECT id, jb FROM t ORDER BY id").returns(&["1|[2, 9]", "2|[1, 2, 9]", r#"3|{"a": 1}"#])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2280.
#[test]
fn should_convert_jsonb_scalars_as_their_types_allow() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [sql("SELECT '1.5'::jsonb::numeric, '2'::jsonb::int, 'true'::jsonb::boolean, '3'::jsonb::float8").returns(&["1.5|2|t|3"]), sql(r#"SELECT '"5"'::jsonb::int"#).fails("22023"), sql("SELECT '[1]'::jsonb::int").fails("22023"), sql("SELECT 'true'::jsonb::int").fails("22023"), sql("SELECT '1e400'::jsonb::float8").fails("22003"), sql("SELECT '1'::json::int").fails("42846"), sql("SELECT 'null'::jsonb::int").returns(&["NULL"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2305.
#[test]
fn should_keep_the_spaces_as_well_as_duplicate_keys_of_a_json_column() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, j JSON)"]);
    let script = [
        sql(r#"INSERT INTO t VALUES (1, '  {"b":  1}  '), (2, '{"a":1,"a":2}')"#)
            .completes("INSERT 0 2"),
        sql("SELECT '[' || j::text || ']' FROM t ORDER BY id")
            .returns(&[r#"[  {"b":  1}  ]"#, r#"[{"a":1,"a":2}]"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2305.
#[test]
fn should_store_the_written_text_of_a_json_column_in_a_text_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE js (id INT PRIMARY KEY, j JSON)",
        r#"INSERT INTO js VALUES (1, '{"b":  1}')"#,
        "CREATE TABLE x (id INT PRIMARY KEY, s TEXT)",
    ]);
    let script = [
        sql("INSERT INTO x SELECT id, j FROM js").completes("INSERT 0 1"),
        sql("INSERT INTO x VALUES (2, NULL), (3, NULL)").completes("INSERT 0 2"),
        sql("UPDATE x SET s = js.j FROM js WHERE x.id = 2").completes("UPDATE 1"),
        sql("UPDATE x SET s = (SELECT j FROM js) WHERE id = 3").completes("UPDATE 1"),
        sql("SELECT s FROM x ORDER BY id").returns(&[
            r#"{"b":  1}"#,
            r#"{"b":  1}"#,
            r#"{"b":  1}"#,
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2379.
#[test]
fn should_return_as_well_as_store_each_kind_of_jsonb_value_from_a_subquery_once() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, j JSONB)",
        r#"INSERT INTO t VALUES (1, '{"a":1,"s":"x","o":{"k":1},"n":null}')"#,
        "CREATE TABLE st (v TEXT)",
    ]);
    let script = [
        sql("SELECT (SELECT j->'s')::text, (SELECT j->'o')::text, (SELECT j->'n')::text, (SELECT j->'zz')::text FROM t").returns(&[r#""x"|{"k": 1}|null|NULL"#]),
        sql("INSERT INTO st SELECT (SELECT j->'a')::text FROM t").completes("INSERT 0 1"),
        sql("INSERT INTO st SELECT (SELECT j->'s')::text FROM t").completes("INSERT 0 1"),
        sql("UPDATE st SET v = (SELECT (SELECT j->'o')::text FROM t) WHERE v = '1'").completes("UPDATE 1"),
        sql("SELECT v FROM st ORDER BY v").returns(&[r#""x""#, r#"{"k": 1}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2403.
#[test]
fn should_name_the_keys_of_a_table_row_with_a_partial_alias_list() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT, y INT)",
        "INSERT INTO g VALUES (1, 2)",
    ]);
    let script = [
        sql("SELECT row_to_json(a) FROM g a(m, n)").returns(&[r#"{"x":1,"y":2}"#]),
        sql("SELECT to_jsonb(a) FROM g a(m)").returns(&[r#"{"x": 1, "y": 2}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2578.
#[test]
fn should_take_a_key_from_more_json_results_as_well_as_in_writes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, data JSONB, v INT)",
        r#"INSERT INTO ev VALUES (1, '{"a":1}', 4)"#,
    ]);
    let script = [
        sql("SELECT to_jsonb(e) - ARRAY['data', 'v'] FROM ev e").returns(&[r#"{"id": 1}"#]),
        sql("SELECT row_to_json(e.*) FROM ev e").returns(&[r#"{"id":1,"data":{"a": 1},"v":4}"#]),
        sql("SELECT jsonb_agg(v) - 0 FROM ev").returns(&["[]"]),
        sql("SELECT jsonb_build_array(1, 2) - 0").returns(&["[2]"]),
        sql(r#"SELECT jsonb_path_query_first('{"a":1,"b":2}', '$') - 'a'"#)
            .returns(&[r#"{"b": 2}"#]),
        sql("SELECT jsonb_insert(data, '{c}', '1') - 'a' FROM ev").returns(&[r#"{"c": 1}"#]),
        sql(r#"SELECT id FROM ev WHERE to_jsonb(ev) - 'data' - 'v' = '{"id":1}'"#).returns(&["1"]),
        sql("UPDATE ev SET data = jsonb_set(data, '{b}', '2') - 'a' RETURNING data")
            .returns(&[r#"{"b": 2}"#]),
        sql(r#"INSERT INTO ev VALUES (2, '{"k":1}', 0) RETURNING to_jsonb(ev) - 'data'"#)
            .returns(&[r#"{"v": 0, "id": 2}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2606.
#[test]
fn should_cast_a_json_null_to_null_in_aggregates_as_well_as_writes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, data JSONB)",
        r#"INSERT INTO ev VALUES (1, '{"n": 5}'), (2, '{"n": null}')"#,
        "CREATE TABLE tg (id INT PRIMARY KEY, a INT, b BOOLEAN, c NUMERIC(5,1))",
    ]);
    let script = [
        sql("SELECT 'null'::jsonb::smallint, 'null'::jsonb::bigint, \
             'null'::jsonb::numeric, 'null'::jsonb::float8")
        .returns(&["NULL|NULL|NULL|NULL"]),
        sql("SELECT sum((data->'n')::int), count((data->'n')::int) FROM ev").returns(&["5|1"]),
        sql(
            "INSERT INTO tg SELECT id, (data->'n')::int, 'null'::jsonb::boolean, \
             (data->'n')::numeric FROM ev",
        )
        .completes("INSERT 0 2"),
        sql("UPDATE tg SET b = ('null'::jsonb)::boolean").completes("UPDATE 2"),
        sql("SELECT a, b, c FROM tg ORDER BY id").returns(&["5|NULL|5.0", "NULL|NULL|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2606.
#[test]
fn should_round_halves_as_well_as_refuse_json_values_that_do_not_fit() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT '2.50'::jsonb::int, '-2.50'::jsonb::int, '2.49'::jsonb::int")
            .returns(&["3|-3|2"]),
        sql("SELECT '32768'::jsonb::smallint").fails("22003"),
        sql("SELECT '2147483647.5'::jsonb::int").fails("22003"),
        sql("SELECT '1e400'::jsonb::bigint").fails("22003"),
        sql(r#"SELECT '"5"'::jsonb::bigint"#).fails("22023"),
        sql("SELECT '[1]'::jsonb::numeric").fails("22023"),
        sql("SELECT '{}'::jsonb::float8").fails("22023"),
        sql(r#"SELECT '"5"'::jsonb::boolean"#).fails("22023"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2614.
#[test]
fn should_store_sql_null_from_a_default_null_through_copy_as_well_as_upsert() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE j2 (id INT PRIMARY KEY, b JSONB DEFAULT NULL, js JSON DEFAULT NULL)",
    ]);
    let script = [
        sql("COPY j2 (id) FROM STDIN")
            .copy_input("1\n")
            .completes("COPY 1"),
        sql("INSERT INTO j2 VALUES (2, '1', '1')").completes("INSERT 0 1"),
        sql(
            "INSERT INTO j2 (id) VALUES (2) ON CONFLICT (id) DO UPDATE SET b = DEFAULT, js \
             = DEFAULT",
        )
        .completes("INSERT 0 1"),
        sql("SELECT id, b IS NULL, js IS NULL FROM j2 ORDER BY id").returns(&["1|t|t", "2|t|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
