//! Open issues about json paths: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2490.
#[test]
fn should_evaluate_lax_json_paths_as_postgresql_does() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE jp (id INT PRIMARY KEY, j JSONB)",
        "INSERT INTO jp VALUES (1, '[1,2]'), (2, '{\"a\":1}'), (3, \
         '{\"items\":[{\"qty\":1},{\"sku\":\"a\"}]}')",
    ]);
    let script = [
        sql(r#"SELECT jsonb_path_query_array('[{"a":1},{}]', '$.a')"#).returns(&["[1]"]),
        sql(r#"SELECT jsonb_path_query_array('[null,{"a":1},{},{"a":2},3]', '$.a')"#)
            .returns(&["[1, 2]"]),
        sql(r#"SELECT jsonb_path_query_array('[[{"a":3}]]', '$.a')"#).returns(&["[]"]),
        sql(r#"SELECT jsonb_path_query_array('[{"a":1},3,{"a":2}]', '$.a.abs()')"#)
            .returns(&["[1, 2]"]),
        sql(r#"SELECT jsonb_path_exists('{"items":[{"sku":"a"},{"qty":1}]}', '$.items.sku')"#)
            .returns(&["t"]),
        sql(r#"SELECT '{"items":[{"qty":1},{"sku":"a"}]}'::jsonb @? '$.items.sku ? (@ == "a")'"#)
            .returns(&["t"]),
        sql(r#"SELECT json_exists(jsonb '[{"a":1},{}]', '$.a')"#).returns(&["t"]),
        sql(r#"SELECT jsonb_path_query_array('{"a":[1,2]}', '$.**')"#)
            .returns(&[r#"[{"a": [1, 2]}, [1, 2], 1, 2]"#]),
        sql(r#"SELECT jsonb_path_query_array('{"a":[1,2]}', '$.**{1 to 2}')"#)
            .returns(&["[[1, 2], 1, 2]"]),
        sql(r#"SELECT jsonb_path_query_array('[{"x":1},{"x":2}]', '$.**.x')"#)
            .returns(&["[1, 2, 1, 2]"]),
        sql(r#"SELECT '{"a":[1,2]}'::jsonb @@ '$.a == 1'"#).returns(&["t"]),
        sql(r#"SELECT '{"a":[1,2]}'::jsonb @@ '2 == $.a'"#).returns(&["t"]),
        sql("SELECT '[1,2]'::jsonb @@ '$ == 2'").returns(&["t"]),
        sql(r#"SELECT '{"a":1}'::jsonb @? 'strict $.zz'"#).returns(&["NULL"]),
        sql("DELETE FROM jp WHERE NOT (j @? '$.items.sku') RETURNING id").returns(&["1", "2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2490.
#[test]
fn should_match_postgresql_examples_for_mixed_jsonpath_elements() {
    // Arrange
    // These static cases exercise mixed JSONPath element types and method
    // examples. They are not a generated PostgreSQL differential oracle.
    let path_cases = [
        (r#"{"a":[1,2]}"#, "$.a[*]", "[1, 2]"),
        (r#"{"a":{"b":1}}"#, "$.a.b", "[1]"),
        (r#"{"a":[{"b":1},{"b":2}]}"#, "$.a.b", "[1, 2]"),
        (r#"{"a":[{"b":[1,2]},{"b":[3]}]}"#, "$.a.b[*]", "[1, 2, 3]"),
        (r#"{"a":[1,2,3]}"#, "$.a[*] ? (@ >= 2)", "[2, 3]"),
        (r#"{"a":[1,2]}"#, "$.**{1 to 2}", "[[1, 2], 1, 2]"),
        (r#"[{"a":1},{}]"#, "$.a", "[1]"),
        (r#"[null,{"a":1},{},{"a":2},3]"#, "$.a", "[1, 2]"),
        (r#"{"a":[1,2]}"#, "$.**", r#"[{"a": [1, 2]}, [1, 2], 1, 2]"#),
        (
            r#"[1,"2",{}]"#,
            "strict $[*].type()",
            r#"["number", "string", "object"]"#,
        ),
        (
            r#"[{"a":1},3,{"a":2}]"#,
            r#"strict $[*] ? (@.type() == "object")"#,
            r#"[{"a": 1}, {"a": 2}]"#,
        ),
    ];
    let mut script = path_cases
        .into_iter()
        .map(|(document, path, expected)| {
            let query = format!("SELECT jsonb_path_query_array('{document}', '{path}')");
            sql(&query).returns(&[expected])
        })
        .collect::<Vec<_>>();
    let predicate_cases = [
        (
            r#"{"items":[{"qty":1},{"sku":"a"}]}"#,
            "@?",
            r#"$.items.sku ? (@ == "a")"#,
            "t",
        ),
        (r#"{"a":[1,2]}"#, "@@", "$.a == 1", "t"),
    ];
    script.extend(
        predicate_cases
            .into_iter()
            .map(|(document, operator, path, expected)| {
                let query = format!("SELECT '{document}'::jsonb {operator} '{path}'");
                sql(&query).returns(&[expected])
            }),
    );
    let mut database = Database::with(&[]);

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2490.
#[test]
fn should_generate_jsonpath_array_examples_from_explicit_expectations() {
    // Arrange
    // The generated values add array and recursive-descent examples. Exact
    // PostgreSQL 18.6 comparison remains blocked: this worktree has no 18.6
    // binary or committed oracle receipt, and 18.7 is not a valid substitute.
    let mut script = Vec::new();
    for (first, second) in [(1, 2), (3, 4), (5, 6)] {
        let document = format!(r#"{{"a":[{first},{second}]}}"#);
        let array_result = format!("[{first}, {second}]");
        let recursive_result =
            format!(r#"[{{"a": [{first}, {second}]}}, [{first}, {second}], {first}, {second}]"#);
        for (path, expected) in [
            ("lax $.a[*]", array_result.clone()),
            ("strict $.a[*]", array_result),
            ("$.**", recursive_result),
        ] {
            let query = format!("SELECT jsonb_path_query_array('{document}', '{path}')");
            script.push(sql(&query).returns(&[&expected]));
        }
    }
    for (document, expected) in [
        (r#"[1,"two",null]"#, r#"["number", "string", "null"]"#),
        (r"[true,{},[]]", r#"["boolean", "object", "array"]"#),
    ] {
        for mode in ["lax", "strict"] {
            let path = format!("{mode} $[*].type()");
            let query = format!("SELECT jsonb_path_query_array('{document}', '{path}')");
            script.push(sql(&query).returns(&[expected]));
        }
    }
    let mut database = Database::with(&[]);

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2493.
#[test]
fn should_accept_the_last_subscript_on_a_value_that_is_not_an_array() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE jp (id INT PRIMARY KEY, j JSONB, x INT)",
        r#"INSERT INTO jp VALUES (1, '[1,2]', 0), (2, '{"a":1}', 0)"#,
    ]);
    let script = [
        sql(r#"SELECT jsonb_path_query_array('{"a":1}', '$[last]')"#).returns(&[r#"[{"a": 1}]"#]),
        sql(r#"SELECT jsonb_path_query_array('[{"a":[1,2]},{"a":0},{}]', '$[*].a[last]')"#)
            .returns(&["[2, 0]"]),
        sql(r#"SELECT jsonb_path_query_array('[1,{"a":1},null,[],[1,2]]', '$[*][last]')"#)
            .returns(&[r#"[1, {"a": 1}, null, 2]"#]),
        sql(r#"SELECT jsonb_path_query_array('{"a":1}', '$.a[0 to last]')"#).returns(&["[1]"]),
        sql(r#"SELECT jsonb_path_query_array('[{"a":1},{"a":[2,1]},{"a":[2,3]},{}]', '$[*] ? (@.a[last] == 1)')"#)
            .returns(&[r#"[{"a": 1}, {"a": [2, 1]}]"#]),
        sql(r#"SELECT jsonb_path_query_array('{"a":1}', 'exists($.a[last])')"#)
            .returns(&["[true]"]),
        sql(r#"SELECT jsonb_path_query_array('{"a":1}', '$.a[last - 1]')"#).returns(&["[]"]),
        sql(r#"SELECT jsonb_path_query_array('{"last":2}', '$."last"')"#).returns(&["[2]"]),
        sql("SELECT id FROM jp WHERE jsonb_path_exists(j, '$[last] ? (@ == 2)')").returns(&["1"]),
        sql("UPDATE jp SET x = 1 WHERE jsonb_path_exists(j, '$[last] ? (@ == 2)')")
            .completes("UPDATE 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2567.
#[test]
fn should_return_null_when_a_strict_path_fails() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, j JSONB)",
        r#"INSERT INTO t VALUES (1, '{"a":1}'), (2, '{"a":[1,2]}')"#,
    ]);
    let script = [
        sql("SELECT id, j @? 'strict $.a[*]' FROM t ORDER BY id").returns(&["1|NULL", "2|t"]),
        sql("SELECT id FROM t WHERE NOT (j @? 'strict $.b')").returns_nothing(),
        sql("SELECT jsonb '[1]' @? 'strict $[5]'").returns(&["NULL"]),
        sql(r#"SELECT jsonb '["1",2]' @? '-$[*]'"#).returns(&["t"]),
        sql(r#"SELECT jsonb '[2,"1"]' @? '-$[*]'"#).returns(&["t"]),
        sql(r#"SELECT jsonb '["1"]' @? '-$[*]'"#).returns(&["f"]),
        sql(r#"SELECT jsonb_path_query_array('["1",2]', '-$[*]')"#).fails("2203B"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2490.
#[test]
fn should_keep_the_errors_as_well_as_answers_of_strict_json_paths() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(r#"SELECT jsonb_path_query_array('[{"a":1},{}]', 'strict $.a')"#).fails("2203A"),
        sql(r#"SELECT jsonb_path_query_array('[{"a":1},3]', 'strict $[*].a')"#).fails("2203A"),
        sql(r#"SELECT jsonb_path_query_array('[{"a":1},{}]', 'strict $[*] ? (@.a == 1)')"#)
            .returns(&[r#"[{"a": 1}]"#]),
        sql(r#"SELECT '[{"a":1},{}]'::jsonb @@ 'strict $[*].a == 1'"#).returns(&["NULL"]),
        sql(r#"SELECT jsonb_path_query_array('[{"a":1},3,null,{"a":2}]', 'lax $[*].a')"#)
            .returns(&["[1, 2]"]),
        sql(r#"SELECT jsonb_path_query_array('{"a":[1,"x",null]}', '$.a.type()')"#)
            .returns(&[r#"["array"]"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2493.
#[test]
fn should_answer_the_last_subscript_on_scalars_as_well_as_in_strict_mode() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT jsonb_path_query_array('1', '$[last]')").returns(&["[1]"]),
        sql(r#"SELECT jsonb_path_exists('"x"', '$[last]')"#).returns(&["t"]),
        sql(r#"SELECT jsonb_path_query_array('{"a":1}', 'strict $[last]')"#).fails("22039"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2567.
#[test]
fn should_return_false_when_a_lax_path_has_no_match() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(r#"SELECT jsonb '{"a":1}' @? '$.b', jsonb '{"a":1}' @@ 'strict $.b == 1'"#)
            .returns(&["f|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
