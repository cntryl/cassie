//! Open issues about set functions: each test shows the right answers.

use crate::support_sql_fixture::sql_fixture_with_config;
use crate::support_sql_script::{sql, Database};
use cassie::config::CassieRuntimeConfig;

/// Refs #2369.
#[test]
fn should_return_the_value_of_a_function_named_in_the_select_list() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE cap (n INT)", "INSERT INTO cap VALUES (1)"]);
    let script = [
        sql("SELECT g FROM cap, generate_series(1, 1) g(i)")
            .names(&["g"])
            .types(&[23])
            .returns(&["1"]),
        sql("SELECT g + 1 FROM generate_series(1, 2) g(i) WHERE g > 1").returns(&["3"]),
        sql("SELECT g FROM (SELECT 1 AS i) g")
            .types(&[2249])
            .returns(&["(1)"]),
        sql("SELECT g FROM (VALUES (7)) t(g), generate_series(1, 1) g(i)").returns(&["7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2373.
#[test]
fn should_return_one_row_per_value_of_a_set_function() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT)", "INSERT INTO t VALUES (1)"]);
    let script = [
        sql("SELECT 1 AS a, generate_series(1, 2)").returns(&["1|1", "1|2"]),
        sql("SELECT 1 AS a, jsonb_array_elements('[1,2]')").returns(&["1|1", "1|2"]),
        sql(r#"SELECT 1 AS a, jsonb_object_keys('{"a":1,"b":2}'), unnest(ARRAY[1,2])"#)
            .returns(&["1|a|1", "1|b|2"]),
        sql(r#"SELECT id, json_object_keys('{"a":1,"b":2}') FROM t"#).returns(&["1|a", "1|b"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2512.
#[test]
fn should_store_the_value_of_a_set_function() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (id SERIAL PRIMARY KEY, j JSONB, js JSON, t TEXT, i INT)",
        "INSERT INTO a (t) VALUES ('base')",
    ]);
    let script = [
        sql("INSERT INTO a(j) SELECT x FROM jsonb_array_elements('[1]') x RETURNING j")
            .returns(&["1"]),
        sql("INSERT INTO a(js) SELECT x FROM json_array_elements('[1]') x RETURNING js")
            .returns(&["1"]),
        sql(
            "UPDATE a SET j = (SELECT x FROM jsonb_array_elements('[6]') x) WHERE t = 'base' \
             RETURNING j",
        )
        .returns(&["6"]),
        sql(r#"INSERT INTO a(t) SELECT x FROM jsonb_array_elements_text('["q"]') x RETURNING t"#)
            .returns(&["q"]),
        sql("INSERT INTO a(i) SELECT x::int FROM jsonb_array_elements('[1]') x RETURNING i")
            .returns(&["1"]),
        sql("INSERT INTO a(i,t) SELECT (x->>'i')::int, x->>'t' FROM \
             jsonb_array_elements('[{\"i\":1,\"t\":\"w\"}]') x RETURNING i, t")
        .returns(&["1|w"]),
        sql("UPDATE a SET j = x FROM jsonb_array_elements('[5]') x WHERE t = 'base' RETURNING j")
            .returns(&["5"]),
        sql("CREATE TABLE cc AS SELECT x FROM jsonb_array_elements('[1]') x").completes("SELECT 1"),
        sql("SELECT x FROM cc").returns(&["1"]),
        sql("SELECT x FROM jsonb_array_elements('[1]') x")
            .names(&["x"])
            .types(&[3802])
            .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2512.
#[test]
fn should_keep_json_set_function_values_across_aggregate_write_contexts() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, doc JSONB, text_value TEXT)",
        "INSERT INTO held VALUES (0, NULL, NULL)",
    ]);
    let script = [
        sql("SELECT x FROM jsonb_array_elements('[1]') AS x")
            .names(&["x"])
            .types(&[3802])
            .returns(&["1"]),
        sql("SELECT x FROM json_array_elements('[1]') AS x")
            .names(&["x"])
            .types(&[114])
            .returns(&["1"]),
        sql("SELECT x FROM jsonb_array_elements_text('[\"a\"]') AS x")
            .names(&["x"])
            .types(&[25])
            .returns(&["a"]),
        sql("SELECT x FROM json_array_elements_text('[\"json-text\"]') AS x")
            .names(&["x"])
            .types(&[25])
            .returns(&["json-text"]),
        sql("SELECT jsonb_agg(x) FROM jsonb_array_elements('[1,2]') AS x").returns(&["[1, 2]"]),
        sql("INSERT INTO held (id, doc) SELECT 1, x FROM \
           jsonb_array_elements('[{\"v\":\"inserted\"}]') AS x RETURNING doc")
        .returns(&["{\"v\": \"inserted\"}"]),
        sql("UPDATE held SET text_value = x->>'v' FROM \
           jsonb_array_elements('[{\"v\":\"updated\"}]') AS x WHERE id = 0 \
           RETURNING text_value")
        .returns(&["updated"]),
        sql("INSERT INTO held (id, text_value) SELECT 3, x FROM \
           json_array_elements_text('[\"json-text\"]') AS x RETURNING text_value")
        .names(&["text_value"])
        .types(&[25])
        .returns(&["json-text"]),
        sql("INSERT INTO held (id, text_value) SELECT 4, x FROM \
           jsonb_array_elements_text('[\"jsonb-text\"]') AS x RETURNING text_value")
        .names(&["text_value"])
        .types(&[25])
        .returns(&["jsonb-text"]),
        sql("INSERT INTO held (id, doc) SELECT 2, jsonb_each('{\"a\":1}')").fails("0A000"),
        sql("SELECT count(*) FROM held").returns(&["4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2512.
#[test]
fn should_store_aliased_json_object_key_sources() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE stored_keys (source TEXT, key TEXT)"]);
    let script = [
        sql("SELECT x FROM json_object_keys('{\"plain\":1}') x")
            .names(&["x"])
            .types(&[25])
            .returns(&["plain"]),
        sql("SELECT x FROM jsonb_object_keys('{\"binary\":1}'::jsonb) x")
            .names(&["x"])
            .types(&[25])
            .returns(&["binary"]),
        sql("INSERT INTO stored_keys SELECT 'json', x FROM json_object_keys('{\"plain\":1}') x")
            .completes("INSERT 0 1"),
        sql("INSERT INTO stored_keys SELECT 'jsonb', x FROM jsonb_object_keys('{\"binary\":1}'::jsonb) x")
            .completes("INSERT 0 1"),
        sql("SELECT source, key FROM stored_keys ORDER BY source")
            .returns(&["json|plain", "jsonb|binary"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2523.
#[test]
fn should_accept_jsonb_object_keys_as_a_source() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE a (t TEXT)"]);
    let script = [
        sql(r#"INSERT INTO a(t) SELECT x FROM jsonb_object_keys('{"q":1}') x"#)
            .completes("INSERT 0 1"),
        sql(r#"SELECT x FROM jsonb_object_keys('{"q":1,"r":2}') x"#).returns(&["q", "r"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2530.
#[test]
fn should_accept_a_function_of_one_value_as_a_source() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT * FROM current_schema()")
            .types(&[19])
            .returns(&["public"]),
        sql("SELECT * FROM current_database()")
            .names(&["current_database"])
            .types(&[19])
            .returns(&["postgres"]),
        sql("SELECT count(*) FROM version()").returns(&["1"]),
        sql("SELECT count(*) FROM now()").returns(&["1"]),
        sql("SELECT * FROM upper('a')")
            .names(&["upper"])
            .types(&[25])
            .returns(&["A"]),
        sql("SELECT * FROM abs(-1) x")
            .names(&["x"])
            .types(&[23])
            .returns(&["1"]),
        sql("SELECT n FROM length('abc') AS l(n)")
            .names(&["n"])
            .types(&[23])
            .returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2563.
#[test]
fn should_return_every_match_of_jsonb_path_query() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, jb JSONB)",
        r#"INSERT INTO t VALUES (1, '{"a":[1,2,3]}'), (2, '{"a":[]}'), (3, NULL)"#,
    ]);
    let script = [
        sql("SELECT jsonb_path_query('[1,2,3]', '$[*]')").returns(&["1", "2", "3"]),
        sql("SELECT id, jsonb_path_query(jb, '$.a[*]') FROM t").returns(&["1|1", "1|2", "1|3"]),
        sql("SELECT jsonb_path_query(NULL::jsonb, '$[*]')").returns_nothing(),
        sql("SELECT id, jsonb_path_query_tz(jb, '$.a[*]') FROM t").returns(&["1|1", "1|2", "1|3"]),
        sql("CREATE TABLE ct AS SELECT jsonb_path_query('[1,2,3]', '$[*]') AS v")
            .completes("SELECT 3"),
        sql("SELECT count(*) FROM ct").returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2563.
#[test]
fn should_refuse_jsonb_path_query_in_a_condition() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, jb JSONB)",
        r#"INSERT INTO t VALUES (1, '{"a":[1,2,3]}')"#,
    ]);
    let statement =
        sql("SELECT id FROM t WHERE jsonb_path_query(jb, '$.a[*]') = '1'").fails("0A000");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2563.
#[test]
fn should_type_json_srfs_with_ordinality_as_bigint() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT * FROM jsonb_path_query('[1,2]', '$[*]') WITH ORDINALITY AS p(v, n)")
            .names(&["v", "n"])
            .types(&[3802, 20])
            .returns(&["1|1", "2|2"]),
        sql(r#"SELECT * FROM jsonb_object_keys('{"a":1}') WITH ORDINALITY AS k(v, n)"#)
            .names(&["v", "n"])
            .types(&[25, 20])
            .returns(&["a|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2373.
#[test]
fn should_evaluate_set_functions_in_the_select_list() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT coalesce(generate_series(1, 100), 0) LIMIT 1").fails("0A000"),
        sql("SELECT CASE WHEN true THEN generate_series(1, 2) END").fails("0A000"),
        sql("SELECT sum(generate_series(1, 3))").fails("0A000"),
        sql("SELECT abs(generate_series(-1, 100)) AS n LIMIT 2").returns(&["1", "0"]),
        sql("SELECT n, generate_series(1, n) FROM (VALUES (1), (2)) t(n) ORDER BY 2 DESC, 1")
            .returns(&["2|2", "1|1", "2|1"]),
        sql("SELECT generate_series(1, 100) + 10 AS n LIMIT 2").returns(&["11", "12"]),
        sql("SELECT jsonb_each('{\"a\":1}')").fails("0A000"),
        sql("SELECT unnest(ARRAY[1], ARRAY[2])").fails("0A000"),
        sql("SELECT generate_series(row_number() OVER (), 2)").fails("0A000"),
        sql("SELECT abs(generate_series(1, row_number() OVER ()))").fails("0A000"),
        sql("SELECT * FROM upper('a') WITH ORDINALITY AS u(v, n)")
            .names(&["v", "n"])
            .types(&[25, 20])
            .returns(&["A|1"]),
        sql("SELECT * FROM abs(-1) WITH ORDINALITY")
            .names(&["abs", "ordinality"])
            .types(&[23, 20])
            .returns(&["1|1"]),
        sql("SELECT 1 UNION SELECT generate_series(1, 1)").returns(&["1"]),
        sql(
            "SELECT id + row_number() OVER (ORDER BY id) AS n FROM (VALUES (1), (2)) t(id) \
             UNION ALL SELECT 7",
        )
        .returns(&["2", "4", "7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2590.
#[test]
fn should_run_generate_series_with_declared_parameters() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("PREPARE g1(int, int) AS SELECT * FROM generate_series($1, $2)").completes("PREPARE"),
        sql("EXECUTE g1(1, 3)").returns(&["1", "2", "3"]),
        sql(
            "PREPARE g2(bigint, bigint, bigint) AS SELECT count(*) FROM generate_series($1, \
             $2, $3) g",
        )
        .completes("PREPARE"),
        sql("EXECUTE g2(1, 10, 2)").returns(&["5"]),
        sql("PREPARE g4(numeric, numeric) AS SELECT * FROM generate_series($1, $2)")
            .completes("PREPARE"),
        sql("EXECUTE g4(1.5, 2.5)").returns(&["1.5", "2.5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2369.
#[test]
fn should_return_a_row_for_a_function_with_several_columns() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [sql(r#"SELECT j FROM jsonb_each('{"a":1}') j"#)
        .types(&[2249])
        .returns(&["(a,1)"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2373.
#[test]
fn should_fill_as_well_as_drop_rows_of_set_functions_in_the_select_list() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT generate_series(1, 3) AS a, unnest(ARRAY['x']) AS b")
            .returns(&["1|x", "2|NULL", "3|NULL"]),
        sql("SELECT 1 AS a, unnest('{}'::int[])").returns_nothing(),
        sql("SELECT 1 AS a, generate_series(1, 0), generate_series(1, 2)")
            .returns(&["1|NULL|1", "1|NULL|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2373.
#[test]
fn should_bound_the_rows_of_a_set_function_by_query_memory() {
    // Arrange
    let statement = "SELECT 1 AS a, generate_series(1, 20000)";
    let mut config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    let ample = sql_fixture_with_config("set-function-ample", &[], config.clone());
    config.limits.query_memory_budget_bytes = 64 * 1024;
    let bounded = sql_fixture_with_config("set-function-bounded", &[], config);

    // Act
    let rows = ample.rows(statement).len();
    let refused = bounded.error(statement).to_string();

    // Assert
    assert_eq!(rows, 20_000);
    assert!(refused.contains("memory"), "{refused}");
}

/// Refs #2523.
#[test]
fn should_read_object_keys_as_a_source_in_every_form() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE d (j JSONB, js JSON, t TEXT)",
        r#"INSERT INTO d VALUES ('{"q":1,"r":2}', '{"q":1,"r":2}', 't')"#,
    ]);
    let script = [
        sql(r#"SELECT x FROM json_object_keys('{"q":1,"r":2}') x"#).returns(&["q", "r"]),
        sql(r#"SELECT * FROM jsonb_object_keys('{"q":1}')"#).returns(&["q"]),
        sql(r#"SELECT * FROM json_object_keys('{"q":1}')"#).returns(&["q"]),
        sql(r#"SELECT name FROM jsonb_object_keys('{"q":1}') AS k(name)"#).returns(&["q"]),
        sql("SELECT d.t, x FROM d, jsonb_object_keys(d.j) x ORDER BY 2").returns(&["t|q", "t|r"]),
        sql("SELECT d.t, k.name FROM d, json_object_keys(d.js) k(name) ORDER BY 2")
            .returns(&["t|q", "t|r"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2530.
#[test]
fn should_join_a_function_of_one_value_beside_a_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE one (n INT)",
        "INSERT INTO one VALUES (1), (2)",
    ]);
    let script = [
        sql("SELECT one.n, s FROM one, current_schema() s ORDER BY 1").returns(&["1|public", "2|public"]),
        sql("SELECT one.n, x FROM one, abs(-one.n) x ORDER BY 1").returns(&["1|1", "2|2"]),
        sql("SELECT one.n, u.v FROM one LEFT JOIN LATERAL upper(one.n::text) u(v) ON true ORDER BY 1").returns(&["1|1", "2|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2563.
#[test]
fn should_refuse_jsonb_path_query_tz_in_a_condition() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, jb JSONB)",
        r#"INSERT INTO t VALUES (1, '{"a":[1,2,3]}')"#,
    ]);
    let script =
        [sql("SELECT id FROM t WHERE jsonb_path_query_tz(jb, '$.a[*]') = '1'").fails("0A000")];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2590.
#[test]
fn should_run_generate_series_with_parameter_types_from_parse() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE one (n INT)",
        "INSERT INTO one VALUES (1), (2)",
    ]);
    let script = [
        sql("SELECT * FROM generate_series($1, $2)").declare(&[23, 23]).bind(&["1", "3"]).returns(&["1", "2", "3"]),
        sql("SELECT count(*) FROM generate_series($1, $2, $3) AS g(x)").declare(&[20, 20, 20]).bind(&["1", "10", "2"]).returns(&["5"]),
        sql("SELECT g.x, o.n FROM generate_series($1, $2) AS g(x) JOIN one o ON o.n = g.x ORDER BY 1").declare(&[23, 23]).bind(&["1", "3"]).returns(&["1|1", "2|2"]),
        sql("PREPARE g5(int, int) AS SELECT g.x FROM generate_series($1, $2) AS g(x) JOIN one o ON o.n = g.x ORDER BY 1").completes("PREPARE"),
        sql("EXECUTE g5(1, 3)").returns(&["1", "2"]),
        sql("SELECT * FROM generate_series($1, $2)").bind(&["1", "3"]).fails("42725"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
