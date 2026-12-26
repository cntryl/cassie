//! Open issues about json: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2190.
#[test]
fn should_join_a_json_value_as_text_with_the_concatenation_operator() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(r#"SELECT '{"a":1}'::json || '{"b":2}'"#).returns(&[r#"{"a":1}{"b":2}"#]),
        sql(r#"SELECT '{"a":1}'::json || $1"#)
            .bind(&["!"])
            .parameter_types(&[25])
            .returns(&[r#"{"a":1}!"#]),
        sql("SELECT 'value=' || json_build_array(1)").returns(&["value=[1]"]),
        sql("SELECT '1'::json || '2'::json").fails("42883"),
        sql(r#"SELECT '{"a":1}'::jsonb || '{"b":2}'"#).returns(&[r#"{"a": 1, "b": 2}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2305.
#[test]
fn should_return_a_json_column_as_it_was_written() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (j JSON)",
        r#"INSERT INTO t VALUES ('{"b": 1, "a": 2}')"#,
    ]);
    let statement = sql("SELECT j FROM t").returns(&[r#"{"b": 1, "a": 2}"#]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2305.
#[test]
fn should_decode_raw_json_documents_in_returning_or_excluded() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE d (id INT PRIMARY KEY, j JSON, jb JSONB)",
        r#"INSERT INTO d VALUES (1, '{"b": 1, "a": 2}', '{"b": 1, "a": 2}')"#,
    ]);
    let script = [
        sql(
            r#"INSERT INTO d VALUES (1, '{"c": 3, "a": 4}', '{"c": 3, "a": 4}') ON CONFLICT
             (id) DO UPDATE SET j = excluded.j, jb = excluded.jb RETURNING j, jb"#,
        )
        .returns(&[r#"{"c": 3, "a": 4}|{"a": 4, "c": 3}"#]),
        sql("SELECT j, jb FROM d").returns(&[r#"{"c": 3, "a": 4}|{"a": 4, "c": 3}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2379.
#[test]
fn should_return_the_text_of_a_jsonb_value_from_a_subquery_once() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, j JSONB)",
        r#"INSERT INTO t VALUES (1, '{"a":1}')"#,
    ]);
    let script = [
        sql("SELECT (SELECT j->'a')::text FROM t").returns(&["1"]),
        sql("SELECT (SELECT j)::text FROM t").returns(&[r#"{"a": 1}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2403.
#[test]
fn should_name_the_keys_of_a_whole_row_by_the_columns_of_the_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE g (x INT, y INT)",
        "INSERT INTO g VALUES (1, 2)",
        "CREATE VIEW gv AS SELECT x, y FROM g",
        "CREATE TABLE j (d JSONB)",
        "INSERT INTO j SELECT to_jsonb(a) FROM g a(m, n)",
    ]);
    let script = [
        sql("SELECT d FROM j").returns(&[r#"{"x": 1, "y": 2}"#]),
        sql("SELECT to_jsonb(a) FROM g a(m, n)").returns(&[r#"{"x": 1, "y": 2}"#]),
        sql("SELECT row_to_json(a) FROM gv a(m, n)").returns(&[r#"{"x":1,"y":2}"#]),
        sql("SELECT row_to_json(a) FROM (SELECT x, y FROM g) a(m, n)")
            .returns(&[r#"{"m":1,"n":2}"#]),
        sql("WITH w AS (SELECT x, y FROM g) SELECT to_jsonb(a) FROM w a(m, n)")
            .returns(&[r#"{"m": 1, "n": 2}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2529.
#[test]
fn should_keep_the_json_type_of_a_computed_column_of_a_derived_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE dp (id INT PRIMARY KEY, uid INT)",
        "INSERT INTO dp VALUES (1, 1), (2, 1)",
    ]);
    let script = [
        sql("SELECT json_agg(y.d) FROM (SELECT json_build_object('a', 1) AS d) y")
            .returns(&[r#"[{"a" : 1}]"#]),
        sql(r#"SELECT json_agg(y.d) FROM (SELECT '{"a":1}'::json AS d) y"#)
            .returns(&[r#"[{"a":1}]"#]),
        sql("SELECT y.d->>'a' FROM (SELECT json_build_object('a', 1) AS d) y").returns(&["1"]),
        sql(r#"SELECT row_to_json(y) FROM (SELECT '{"a":1}'::json AS d) y"#)
            .returns(&[r#"{"d":{"a":1}}"#]),
        sql(r#"SELECT row_to_json(y) FROM (SELECT '{"a":1}'::text AS d) y"#)
            .returns(&[r#"{"d":"{\"a\":1}"}"#]),
        sql(
            "SELECT json_build_object('k', y.d) FROM dp CROSS JOIN LATERAL (SELECT \
             json_build_array(dp.id) AS d) y ORDER BY dp.id",
        )
        .returns(&[r#"{"k" : [1]}"#, r#"{"k" : [2]}"#]),
        sql("SELECT json_agg((SELECT json_agg(x.id) FROM dp x WHERE x.uid = o.uid)) FROM dp o")
            .returns(&["[[1, 2], [1, 2]]"]),
        sql(
            "SELECT json_agg((SELECT json_agg(x.id) FROM dp x WHERE x.uid = o.uid)) \
             FILTER (WHERE o.id = 1) FROM dp o",
        )
        .returns(&["[[1, 2]]"]),
        sql(
            "SELECT json_build_object('d', (SELECT json_agg(x.id) FROM dp x \
             WHERE x.uid = o.uid)::json) FROM dp o WHERE o.id = 1",
        )
        .returns(&[r#"{"d" : [1, 2]}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2529.
#[test]
fn should_keep_the_json_type_of_a_computed_column_of_a_with_query() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE dp (id INT PRIMARY KEY, uid INT)",
        "INSERT INTO dp VALUES (1, 1), (2, 1)",
    ]);
    let statement = sql(
        "WITH w AS (SELECT json_object_agg(id, uid) d FROM dp GROUP BY uid) SELECT \
         json_agg(w.d) FROM w",
    )
    .returns(&[r#"[{ "1" : 1, "2" : 1 }]"#]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2529.
#[test]
fn should_keep_the_json_type_of_a_computed_column_of_a_view() {
    // Arrange
    let mut database = Database::with(&["CREATE VIEW jv AS SELECT json_build_object('a', 1) AS d"]);
    let statement = sql("SELECT d->>'a' FROM jv").returns(&["1"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2529.
#[test]
fn should_store_the_json_value_of_a_derived_table_in_a_new_table() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(
            "CREATE TABLE st AS SELECT json_build_object('k', y.d) v FROM (SELECT \
             json_build_array(1) AS d) y",
        )
        .completes("SELECT 1"),
        sql("SELECT v FROM st").returns(&[r#"{"k" : [1]}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2529.
#[test]
fn should_keep_nested_json_operators_across_derived_view_materialized_tables() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE source (id INT PRIMARY KEY)",
        "INSERT INTO source VALUES (1), (2)",
        "CREATE TABLE nested_insert (j JSONB)",
        "CREATE TABLE nested_json_insert (j JSON)",
    ]);
    let script = [
        sql("SELECT json_array_length('[1,2]'::json)").returns(&["2"]),
        sql("SELECT d.length FROM (SELECT json_array_length(to_json(ARRAY[id])) AS length \
           FROM source) d ORDER BY d.length")
            .returns(&["1", "1"]),
        sql("SELECT q.length FROM (SELECT d.length FROM (SELECT \
           json_array_length(to_json(ARRAY[id])) AS length, id FROM source) d) q \
           ORDER BY q.length")
            .returns(&["1", "1"]),
        sql("WITH sized AS (SELECT json_array_length(to_json(ARRAY[id])) AS length \
           FROM source) SELECT length FROM sized ORDER BY length")
            .returns(&["1", "1"]),
        sql("SELECT d.j #> '{a,b}' FROM (SELECT id, jsonb_build_object('a', \
           jsonb_build_object('b', id)) AS j FROM source) d ORDER BY d.id")
            .returns(&["1", "2"]),
        sql("SELECT q.j->'a'->>'b' FROM (SELECT d.j FROM (SELECT \
           jsonb_build_object('a', jsonb_build_object('b', id)) AS j FROM source) d) q \
           ORDER BY q.j->'a'->>'b'")
            .returns(&["1", "2"]),
        sql("SELECT to_json(d.j)->'a' FROM (SELECT jsonb_build_object('a', id) AS j \
           FROM source) d ORDER BY d.j->'a'")
            .returns(&["1", "2"]),
        sql("SELECT q.j #> '{a,b}' FROM (SELECT d.j FROM (SELECT id, \
           json_build_object('a', json_build_object('b', id, 'items', ARRAY[id, id + 1]))::JSON \
           AS j FROM source) d) q ORDER BY q.j #> '{a,b}'")
            .returns(&["1", "2"]),
        sql("SELECT q.j->'a'->>'b' FROM (SELECT d.j FROM (SELECT id, \
           json_build_object('a', json_build_object('b', id, 'items', ARRAY[id, id + 1]))::JSON \
           AS j FROM source) d) q ORDER BY q.j #> '{a,b}'")
            .returns(&["1", "2"]),
        sql("SELECT json_array_length(q.j->'a'->'items') FROM (SELECT d.j FROM \
           (SELECT json_build_object('a', json_build_object('b', id, \
           'items', ARRAY[id, id + 1]))::JSON AS j FROM source) d) q \
           ORDER BY q.j #> '{a,b}'")
            .returns(&["2", "2"]),
        sql("CREATE VIEW json_doc_view AS SELECT id, \
           jsonb_build_object('a', jsonb_build_object('b', id)) AS j, \
           json_array_length(to_json(ARRAY[id])) AS length FROM source")
            .completes("CREATE VIEW"),
        sql("SELECT j #> '{a,b}' FROM json_doc_view ORDER BY id").returns(&["1", "2"]),
        sql("SELECT length FROM json_doc_view ORDER BY id").returns(&["1", "1"]),
        sql("CREATE VIEW json_only_view AS SELECT id, \
           json_build_object('a', json_build_object('b', id, 'items', ARRAY[id, id + 1]))::JSON AS j \
           FROM source")
            .completes("CREATE VIEW"),
        sql("SELECT j #> '{a,b}', json_array_length(j->'a'->'items') \
           FROM json_only_view ORDER BY id")
            .returns(&["1|2", "2|2"]),
        sql("SELECT j->'a'->>'b' FROM json_only_view ORDER BY id").returns(&["1", "2"]),
        sql("CREATE MATERIALIZED VIEW json_docs AS SELECT \
           jsonb_build_object('a', jsonb_build_object('b', id)) AS j, \
           json_array_length(to_json(ARRAY[id])) AS length FROM source")
            .completes("SELECT 2"),
        sql("SELECT j->'a'->>'b' FROM json_docs ORDER BY j #> '{a,b}'")
            .returns(&["1", "2"]),
        sql("SELECT length FROM json_docs ORDER BY length").returns(&["1", "1"]),
        sql("CREATE MATERIALIZED VIEW json_only_docs AS SELECT id, \
           json_build_object('a', json_build_object('b', id, 'items', ARRAY[id, id + 1]))::JSON AS j \
           FROM source")
            .completes("SELECT 2"),
        sql("SELECT j #> '{a,b}', json_array_length(j->'a'->'items') \
           FROM json_only_docs ORDER BY id")
            .returns(&["1|2", "2|2"]),
        sql("SELECT j->'a'->>'b' FROM json_only_docs ORDER BY id").returns(&["1", "2"]),
        sql("INSERT INTO nested_insert SELECT d.j FROM (SELECT id, \
           jsonb_build_object('a', jsonb_build_object('b', id)) AS j FROM source) d \
           WHERE d.id = 2 RETURNING j")
            .returns(&["{\"a\": {\"b\": 2}}"]),
        sql("SELECT j->'a'->>'b' FROM nested_insert").returns(&["2"]),
        sql("INSERT INTO nested_json_insert SELECT d.j FROM (SELECT id, \
           json_build_object('a', json_build_object('b', id, 'items', ARRAY[id, id + 1]))::JSON AS j \
           FROM source) d WHERE d.id = 2 RETURNING j")
            .returns(&["{\"a\" : {\"b\" : 2, \"items\" : [2,3]}}"]),
        sql("SELECT j #> '{a,b}', json_array_length(j->'a'->'items') \
           FROM nested_json_insert")
            .returns(&["2|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2529.
#[test]
fn should_keep_to_json_output_as_json_through_derived_with_queries() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE source (id INT PRIMARY KEY)",
        "INSERT INTO source VALUES (1), (2)",
    ]);
    let script = [
        sql("SELECT q.j->>0 FROM (SELECT id, to_json(ARRAY[id]) AS j FROM source) q ORDER BY id")
            .returns(&["1", "2"]),
        sql(
            "WITH typed AS (SELECT q.id, q.j FROM (SELECT id, to_json(ARRAY[id]) AS j FROM source) q) \
             SELECT json_agg(j ORDER BY id)->0->>0 FROM typed",
        )
        .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2561.
#[test]
fn should_keep_json_agg_a_json_value_inside_other_functions() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql("SELECT json_build_object('total', count(*), 'rows', \
             json_agg(json_build_object('id', id, 'n', n) ORDER BY id)) FROM t")
        .returns(&[r#"{"total" : 2, "rows" : [{"id" : 1, "n" : 10}, {"id" : 2, "n" : 20}]}"#]),
        sql("SELECT json_agg(n)->0 FROM t").returns(&["10"]),
        sql("SELECT json_object_agg(id, n)->>'1' FROM t").returns(&["10"]),
        sql("SELECT json_agg(n)::jsonb FROM t").returns(&["[10, 20]"]),
        sql("SELECT to_json(json_agg(n)) FROM t").returns(&["[10, 20]"]),
        sql("SELECT to_json(json_object_agg(id, n ORDER BY id)) FROM t")
            .returns(&[r#"{ "1" : 10, "2" : 20 }"#]),
        sql("SELECT json_build_array(json_object_agg(id, n)) FROM t")
            .returns(&[r#"[{ "1" : 10, "2" : 20 }]"#]),
        sql("SELECT jsonb_build_object('a', json_agg(n)) FROM t").returns(&[r#"{"a": [10, 20]}"#]),
        sql("SELECT json_build_object('a', json_agg(n) FILTER (WHERE n > 10)) FROM t")
            .returns(&[r#"{"a" : [20]}"#]),
        sql(
            "SELECT json_build_object('rows', json_agg(n ORDER BY id)) FROM t \
           HAVING count(*) = 2",
        )
        .returns(&[r#"{"rows" : [10, 20]}"#]),
        sql("SELECT json_agg(n ORDER BY id) FROM t HAVING count(*) = 2").returns(&["[10, 20]"]),
        sql(
            "SELECT json_build_array(json_object_agg(id, n ORDER BY id) \
           FILTER (WHERE id = 1)) FROM t HAVING count(*) = 2",
        )
        .returns(&[r#"[{ "1" : 10 }]"#]),
        sql(
            "SELECT json_build_object('rows', json_object_agg(id, n ORDER BY id) \
           FILTER (WHERE n > 10)) FROM t HAVING count(*) = 2",
        )
        .returns(&[r#"{"rows" : { "2" : 20 }}"#]),
        sql("SELECT id, json_build_object('a', json_agg(n)) FROM t GROUP BY id ORDER BY id")
            .returns(&[r#"1|{"a" : [10]}"#, r#"2|{"a" : [20]}"#]),
        sql(
            "SELECT id, json_build_object('rows', json_object_agg(id, n ORDER BY id)) \
           FROM t GROUP BY id ORDER BY id",
        )
        .returns(&[
            r#"1|{"rows" : { "1" : 10 }}"#,
            r#"2|{"rows" : { "2" : 20 }}"#,
        ]),
        sql(
            "SELECT jsonb_build_array(json_agg(n ORDER BY id) FILTER (WHERE n > 10)) \
           FROM t HAVING count(*) = 2",
        )
        .returns(&["[[20]]"]),
        sql(
            "SELECT jsonb_build_object('rows', json_object_agg(id, n ORDER BY id) \
           FILTER (WHERE id = 1)) FROM t HAVING count(*) = 2",
        )
        .returns(&["{\"rows\": {\"1\": 10}}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2561.
#[test]
fn should_keep_jsonb_aggregates_inside_builders_having_ctas() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE source (id INT PRIMARY KEY, doc JSON)",
        r#"INSERT INTO source VALUES (1, '{"a":1}'), (2, '{"a":2}')"#,
    ]);
    let script = [
        sql("SELECT jsonb_build_array(jsonb_agg(doc ORDER BY id)) FROM source")
            .returns(&["[[{\"a\": 1}, {\"a\": 2}]]"]),
        sql(
            "SELECT jsonb_build_object('rows', jsonb_agg(doc ORDER BY id)) FROM source \
           HAVING count(*) = 2",
        )
        .returns(&["{\"rows\": [{\"a\": 1}, {\"a\": 2}]}"]),
        sql("SELECT jsonb_object_agg(id, doc ORDER BY id) FROM source")
            .returns(&["{\"1\": {\"a\": 1}, \"2\": {\"a\": 2}}"]),
        sql(
            "SELECT jsonb_build_object('nested', jsonb_build_object('rows', \
           jsonb_object_agg(id, doc ORDER BY id))) FROM source",
        )
        .returns(&["{\"nested\": {\"rows\": {\"1\": {\"a\": 1}, \
               \"2\": {\"a\": 2}}}}"]),
        sql(
            "SELECT jsonb_build_object('rows', jsonb_agg(doc ORDER BY id) \
           FILTER (WHERE id = 1)) FROM source HAVING count(*) = 2",
        )
        .returns(&["{\"rows\": [{\"a\": 1}]}"]),
        sql(
            "SELECT jsonb_build_array(jsonb_object_agg(id, doc ORDER BY id) \
           FILTER (WHERE id = 1)) FROM source HAVING count(*) = 2",
        )
        .returns(&["[{\"1\": {\"a\": 1}}]"]),
        sql(
            "SELECT jsonb_build_object('rows', jsonb_object_agg(id, doc ORDER BY id) \
           FILTER (WHERE id = 2)) FROM source HAVING count(*) = 2",
        )
        .returns(&["{\"rows\": {\"2\": {\"a\": 2}}}"]),
        sql(
            "SELECT id, jsonb_build_object('rows', jsonb_object_agg(id, doc ORDER BY id)) \
           FROM source GROUP BY id ORDER BY id",
        )
        .returns(&[
            "1|{\"rows\": {\"1\": {\"a\": 1}}}",
            "2|{\"rows\": {\"2\": {\"a\": 2}}}",
        ]),
        sql("SELECT row_to_json(r)::jsonb->'doc' FROM (SELECT doc FROM source WHERE id = 1) r")
            .returns(&["{\"a\": 1}"]),
        sql(
            "CREATE TABLE nested_docs AS SELECT jsonb_build_object('rows', \
           jsonb_agg(doc ORDER BY id)) AS body FROM source",
        )
        .completes("SELECT 1"),
        sql("SELECT body FROM nested_docs").returns(&["{\"rows\": [{\"a\": 1}, {\"a\": 2}]}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2561.
#[test]
fn should_store_json_agg_as_a_json_value() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20)",
        "CREATE TABLE doc (id INT PRIMARY KEY, j JSONB)",
    ]);
    let script = [
        sql("INSERT INTO doc SELECT 2, json_build_object('a', json_agg(n))::jsonb FROM t")
            .completes("INSERT 0 1"),
        sql("SELECT j FROM doc").returns(&[r#"{"a": [10, 20]}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2561.
#[test]
fn should_cover_missing_json_aggregate_contexts() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE aggregate_source (id INT PRIMARY KEY, n INT)",
        "INSERT INTO aggregate_source VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql("SELECT json_build_array(json_agg(n ORDER BY id))->0->>1 FROM aggregate_source")
            .returns(&["20"]),
        sql(
            "SELECT jsonb_build_array(json_object_agg(id, n ORDER BY id))->0->>'1' \
             FROM aggregate_source",
        )
        .returns(&["10"]),
        sql("SELECT json_agg(n ORDER BY id)->>0 FROM aggregate_source").returns(&["10"]),
        sql("SELECT (json_object_agg(id, n ORDER BY id)::jsonb)->'1' FROM aggregate_source")
            .returns(&["10"]),
        sql(
            "SELECT id, json_build_array(json_agg(n ORDER BY n) FILTER (WHERE n >= 10))->0->>0 \
             FROM aggregate_source GROUP BY id HAVING count(*) = 1 ORDER BY id",
        )
        .returns(&["1|10", "2|20"]),
        sql(
            "CREATE TABLE nested_aggregate AS SELECT json_build_object( \
             'rows', json_agg(n ORDER BY id), 'by_id', json_object_agg(id, n ORDER BY id)) AS body \
             FROM aggregate_source",
        )
        .completes("SELECT 1"),
        sql("SELECT body->'rows'->>0, body->'by_id'->>'1' FROM nested_aggregate")
            .returns(&["10|10"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2565.
#[test]
fn should_read_a_jsonb_value_by_subscript() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, jb JSONB, s TEXT)",
        "INSERT INTO t VALUES (1, '{\"a\":1,\"b\":{\"c\":\"x\"},\"d\":[1,2]}', 'abc'), (2, \
         '{\"a\":2}', NULL)",
        "CREATE TABLE inserted (value JSONB)",
    ]);
    let script = [
        sql("SELECT id, jb['a'], jb->'a' FROM t ORDER BY id").returns(&["1|1|1", "2|2|2"]),
        sql("SELECT jb['b']['c'], jb['d'][0], jb['d'][-1] FROM t WHERE id = 1")
            .returns(&[r#""x"|1|2"#]),
        sql("SELECT (jb -> 'b')['c'] FROM t WHERE id = 1").returns(&[r#""x""#]),
        sql(r#"SELECT ('{"a": 1}'::jsonb)['a']"#).returns(&["1"]),
        sql("SELECT (SELECT jb FROM t WHERE id = 1)['a']").returns(&["1"]),
        sql("SELECT id FROM t WHERE jb['a'] = '1'").returns(&["1"]),
        sql("SELECT id FROM t ORDER BY jb['a']").returns(&["1", "2"]),
        sql("INSERT INTO inserted SELECT jb['a'] FROM t WHERE id = 1 RETURNING value")
            .returns(&["1"]),
        sql("DELETE FROM t WHERE id = 2 AND jb['a'] IS NULL").completes("DELETE 0"),
        sql("UPDATE t SET jb = jb['b'] WHERE id = 1 RETURNING jb").returns(&[r#"{"c": "x"}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2565.
#[test]
fn should_store_a_jsonb_value_by_subscript() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, jb JSONB)",
        r#"INSERT INTO t VALUES (1, '{"a":1,"b":{"c":"x"},"d":[1,2],"source":null}')"#,
    ]);
    let script = [
        sql("UPDATE t SET jb['a'] = '5' WHERE id = 1").completes("UPDATE 1"),
        sql("UPDATE t SET jb['d'][-1] = '9' WHERE id = 1").completes("UPDATE 1"),
        sql("UPDATE t SET jb['source'] = '{\"z\":1}'::json WHERE id = 1").completes("UPDATE 1"),
        sql("SELECT jb FROM t")
            .returns(&[r#"{"a": 5, "b": {"c": "x"}, "d": [1, 9], "source": {"z": 1}}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2565.
#[test]
fn should_refuse_a_subscript_on_a_value_without_elements() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, j JSON, s TEXT)",
        r#"INSERT INTO t VALUES (1, '{"a":1}', 'abc')"#,
    ]);
    let script = [
        sql("SELECT s[1] FROM t").fails("42804"),
        sql("SELECT id FROM t WHERE s[1] IS NULL").fails("42804"),
        sql("SELECT id[1] FROM t").fails("42804"),
        sql("SELECT j['a'] FROM t").fails("42804"),
        sql("SELECT s FROM t WHERE id = 1").returns(&["abc"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2568.
#[test]
fn should_leave_null_out_of_json_array() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10), (3, NULL)",
    ]);
    let script = [
        sql("SELECT JSON_ARRAY(1, NULL, 2)").returns(&["[1, 2]"]),
        sql("SELECT JSON_ARRAY(n, id) FROM t WHERE id = 3").returns(&["[3]"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2568.
#[test]
fn should_accept_the_null_clause_of_json_array() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10), (3, NULL)",
    ]);
    let script = [
        sql("SELECT JSON_ARRAY(n, 5 NULL ON NULL) FROM t WHERE id = 3").returns(&["[null, 5]"]),
        sql("SELECT JSON_ARRAY(n, 5 ABSENT ON NULL) FROM t WHERE id = 3").returns(&["[5]"]),
        sql("SELECT JSON_ARRAY(n, n RETURNING jsonb) FROM t WHERE id = 1").returns(&["[10, 10]"]),
        sql("SELECT JSON_ARRAY(NULL NULL ON NULL RETURNING jsonb), \
             pg_typeof(JSON_ARRAY(NULL NULL ON NULL RETURNING jsonb)), \
             JSON_ARRAY(NULL RETURNING jsonb)")
        .returns(&["[null]|jsonb|[]"]),
        sql("SELECT JSON_ARRAY(), JSON_ARRAY(RETURNING jsonb), \
             pg_typeof(JSON_ARRAY(RETURNING jsonb))")
        .returns(&["[]|[]|jsonb"]),
        // The form with a query takes no NULL clause and always leaves NULL out.
        sql("SELECT JSON_ARRAY(SELECT n FROM t ORDER BY n RETURNING jsonb)").returns(&["[10]"]),
        sql("SELECT JSON_ARRAY(RETURNING json), json_build_array(NULL), jsonb_build_array(NULL)")
            .returns(&["[]|[null]|[null]"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2578.
#[test]
fn should_take_a_key_from_the_result_of_a_json_function() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, data JSONB, v INT)",
        r#"INSERT INTO ev VALUES (1, '{"a":1}', 4)"#,
    ]);
    let script = [
        sql("SELECT to_jsonb(e) - 'data' FROM ev e").returns(&[r#"{"v": 4, "id": 1}"#]),
        sql("SELECT jsonb_build_object('a', 1, 'b', 2) - 'a'").returns(&[r#"{"b": 2}"#]),
        sql("SELECT jsonb_set(data, '{b}', '3') - 'a' FROM ev").returns(&[r#"{"b": 3}"#]),
        sql("SELECT jsonb_strip_nulls(data) - 'a' FROM ev").returns(&["{}"]),
        sql("SELECT coalesce(data, '{}') - 'a' FROM ev").returns(&["{}"]),
        sql("SELECT jsonb_object_agg(id, v) - '1' FROM ev").returns(&["{}"]),
        sql("SELECT to_jsonb(e.*) - 'data' FROM ev e").returns(&[r#"{"v": 4, "id": 1}"#]),
        sql("SELECT jsonb_build_object('a', 1, 'b', 2) - $1")
            .bind(&["a"])
            .parameter_types(&[25])
            .returns(&[r#"{"b": 2}"#]),
        sql("SELECT nullif(data, '{}') - 'a', greatest(data, '{}') - 'a' FROM ev")
            .returns(&["{}|{}"]),
        sql("SELECT greatest(data, '{}'::jsonb) - 'missing' FROM ev").returns(&[r#"{"a": 1}"#]),
        sql("SELECT greatest('10'::jsonb, '9'::jsonb), least('10'::jsonb, '9'::jsonb)")
            .returns(&["10|9"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2606.
#[test]
fn should_cast_a_json_null_to_null() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, data JSONB)",
        r#"INSERT INTO ev VALUES (1, '{"n": 5}'), (2, '{"n": null}')"#,
    ]);
    let script = [
        sql("SELECT id FROM ev WHERE (data->'n')::int > 3").returns(&["1"]),
        sql(
            "SELECT (data->'n')::smallint, (data->'n')::bigint, (data->'n')::numeric FROM ev \
             ORDER BY id",
        )
        .returns(&["5|5|5", "NULL|NULL|NULL"]),
        sql("SELECT (data->'n')::real, (data->'n')::double precision FROM ev ORDER BY id")
            .returns(&["5|5", "NULL|NULL"]),
        sql("SELECT ('null'::jsonb)::boolean").returns(&["NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2606.
#[test]
fn should_round_a_json_number_that_is_cast_to_an_integer() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT ('1.50'::jsonb)::int").returns(&["2"]),
        sql("SELECT ('1.50'::jsonb)::bigint, ('-1.50'::jsonb)::smallint").returns(&["2|-2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2614.
#[test]
fn should_store_sql_null_for_a_jsonb_column_with_default_null() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE j2 (id INT PRIMARY KEY, b JSONB DEFAULT NULL, js JSON DEFAULT NULL)",
        "CREATE TABLE j3 (id INT PRIMARY KEY, b JSONB DEFAULT NULL::jsonb)",
        "CREATE TABLE j4 (id INT PRIMARY KEY, b JSONB)",
        "ALTER TABLE j4 ALTER COLUMN b SET DEFAULT NULL",
        "CREATE TABLE j5 (id INT PRIMARY KEY)",
        "ALTER TABLE j5 ADD COLUMN b JSONB DEFAULT NULL",
    ]);
    let script = [
        sql("INSERT INTO j2 (id) VALUES (1)").completes("INSERT 0 1"),
        sql("INSERT INTO j2 (id, b, js) VALUES (2, DEFAULT, DEFAULT)").completes("INSERT 0 1"),
        sql("INSERT INTO j2 (id, b, js) VALUES (3, '1', '1')").completes("INSERT 0 1"),
        sql("UPDATE j2 SET b = DEFAULT, js = DEFAULT WHERE id = 3").completes("UPDATE 1"),
        sql("SELECT id, b, b IS NULL, js, js IS NULL FROM j2 ORDER BY id").returns(&[
            "1|NULL|t|NULL|t",
            "2|NULL|t|NULL|t",
            "3|NULL|t|NULL|t",
        ]),
        sql("INSERT INTO j3 (id) VALUES (1) RETURNING b, b IS NULL").returns(&["NULL|t"]),
        sql("INSERT INTO j4 (id) VALUES (1) RETURNING b, b IS NULL").returns(&["NULL|t"]),
        sql("INSERT INTO j5 (id) VALUES (1) RETURNING b, b IS NULL").returns(&["NULL|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2614.
#[test]
fn should_distinguish_a_json_document_null_default_from_a_sql_null_default() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE defaults (id INT PRIMARY KEY, a JSON DEFAULT NULL, b JSONB DEFAULT 'null')",
    ]);
    let script = [
        sql("INSERT INTO defaults (id) VALUES (1)").completes("INSERT 0 1"),
        sql("SELECT a IS NULL, b IS NULL, b FROM defaults").returns(&["t|f|null"]),
        sql("ALTER TABLE defaults ALTER COLUMN b SET DEFAULT NULL::jsonb").completes("ALTER TABLE"),
        sql("UPDATE defaults SET b = DEFAULT WHERE id = 1").completes("UPDATE 1"),
        sql("SELECT a IS NULL, b IS NULL FROM defaults").returns(&["t|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2614.
#[test]
fn should_refuse_default_null_in_a_required_jsonb_column() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE j6 (id INT PRIMARY KEY, b JSONB NOT NULL DEFAULT NULL)"]);
    let script = [
        sql("INSERT INTO j6 (id) VALUES (1)").fails("23502"),
        sql("SELECT count(*) FROM j6").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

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
