//! Open issues about the SQL/JSON functions and other absent forms: each
//! test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2580.
#[test]
fn should_read_a_scalar_with_json_value() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, data JSONB)",
        r#"INSERT INTO ev VALUES (1, '{"a":1,"tags":["x"]}')"#,
    ]);
    let script = [
        sql("SELECT JSON_VALUE(data, '$.a' RETURNING int) FROM ev")
            .names(&["json_value"])
            .types(&[23])
            .returns(&["1"]),
        sql("SELECT JSON_VALUE(data, '$.a') FROM ev")
            .types(&[25])
            .returns(&["1"]),
        sql(
            "SELECT JSON_VALUE(data, '$.zz'), JSON_VALUE(data, '$.zz' DEFAULT 7 ON EMPTY) \
             FROM ev",
        )
        .returns(&["NULL|7"]),
        sql(
            "SELECT JSON_VALUE(data, '$.tags'), JSON_VALUE(data, '$.tags' DEFAULT 'd' ON \
             ERROR) FROM ev",
        )
        .returns(&["NULL|d"]),
        sql("SELECT JSON_VALUE(data, '$.zz' ERROR ON EMPTY ERROR ON ERROR) FROM ev").fails("22035"),
        sql("SELECT JSON_VALUE(data, 'strict $.zz' ERROR ON ERROR) FROM ev").fails("2203A"),
        sql("SELECT JSON_VALUE(data, '$.tags' ERROR ON ERROR) FROM ev").fails("2203F"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2580.
#[test]
fn should_read_a_document_with_json_query() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, data JSONB)",
        r#"INSERT INTO ev VALUES (1, '{"a":1,"tags":["x"]}')"#,
    ]);
    let script = [
        sql("SELECT JSON_QUERY(data, '$.tags') FROM ev")
            .names(&["json_query"])
            .types(&[3802])
            .returns(&[r#"["x"]"#]),
        sql(
            "SELECT JSON_QUERY(data, '$.zz'), JSON_QUERY(data, '$.zz' EMPTY ARRAY ON \
             EMPTY), JSON_QUERY(data, '$.a' RETURNING jsonb) FROM ev",
        )
        .returns(&["NULL|[]|1"]),
        sql("SELECT JSON_QUERY(data, '$.zz' ERROR ON EMPTY ERROR ON ERROR) FROM ev").fails("22035"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2580.
#[test]
fn should_name_the_column_of_json_exists_as_postgresql_does() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, data JSONB)",
        r#"INSERT INTO ev VALUES (1, '{"a":1,"tags":["x"]}')"#,
    ]);
    let script = [sql("SELECT JSON_EXISTS(data, '$.a') FROM ev")
        .names(&["json_exists"])
        .returns(&["t"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2580.
#[test]
fn should_test_a_text_with_is_json() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(r#"SELECT '{"a":1}' IS JSON, '[1]' IS JSON ARRAY, '[1]' IS JSON OBJECT, '1' IS JSON SCALAR"#).returns(&["t|t|f|t"]),
        sql("SELECT 'x' IS JSON, 'x' IS NOT JSON, '1' IS JSON VALUE, NULL::text IS JSON").returns(&["f|t|t|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2580.
#[test]
fn should_update_one_key_of_a_jsonb_column_by_subscript() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, data JSONB)",
        r#"INSERT INTO ev VALUES (1, '{"a":1,"tags":["x"]}')"#,
    ]);
    let script = [
        sql("UPDATE ev SET data['a'] = '5' WHERE id = 1").completes("UPDATE 1"),
        sql("SELECT data FROM ev").returns(&[r#"{"a": 5, "tags": ["x"]}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2580.
#[test]
fn should_convert_numbers_to_hex_as_well_as_bytes_to_text() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT to_hex(255), to_hex(-1), to_hex(255::bigint)").returns(&["ff|ffffffff|ff"]),
        sql(r"SELECT convert_from('\xc3a4', 'UTF8')").returns(&["ä"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2580.
#[test]
fn should_create_a_table_with_select_into() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ev (id INT PRIMARY KEY, data JSONB)",
        r#"INSERT INTO ev VALUES (1, '{"a":1,"tags":["x"]}')"#,
    ]);
    let script = [
        sql("SELECT * INTO copy1 FROM ev").completes("SELECT 1"),
        sql("SELECT id, data FROM copy1").returns(&[r#"1|{"a": 1, "tags": ["x"]}"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2580. The answers are those of `PostgreSQL` 19.
#[test]
fn should_choose_the_result_of_json_functions_for_each_behavior() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT JSON_VALUE('{\"a\":\"x\"}'::jsonb, '$.a' RETURNING int)").returns(&["NULL"]),
        sql("SELECT JSON_VALUE('{\"a\":\"x\"}'::jsonb, '$.a' RETURNING int ERROR ON ERROR)")
            .fails("22P02"),
        sql("SELECT JSON_VALUE('{\"a\":\"x\"}'::jsonb, '$.a' RETURNING int DEFAULT 3 ON ERROR)")
            .returns(&["3"]),
        sql("SELECT JSON_VALUE('{\"a\":true}', '$.a'), JSON_VALUE('{\"a\":null}', '$.a')")
            .returns(&["t|NULL"]),
        sql("SELECT JSON_VALUE('[1,2]'::jsonb, '$[*]' ERROR ON ERROR)").fails("22034"),
        sql("SELECT JSON_QUERY('[1,2]'::jsonb, '$[*]'), JSON_QUERY('[1,2]'::jsonb, '$[*]' WITH WRAPPER), JSON_QUERY('[1]'::jsonb, '$[*]' WITH CONDITIONAL WRAPPER)")
            .returns(&["NULL|[1, 2]|1"]),
        sql("SELECT JSON_QUERY('[1,2]'::jsonb, '$[*]' ERROR ON ERROR)").fails("22034"),
        sql("SELECT JSON_QUERY('{}'::jsonb, '$.z' EMPTY OBJECT ON EMPTY), JSON_QUERY('{}'::jsonb, '$.z' DEFAULT '[9]' ON EMPTY)")
            .returns(&["{}|[9]"]),
        sql("SELECT JSON_VALUE(NULL::jsonb, '$.a'), JSON_QUERY(NULL::jsonb, '$')")
            .returns(&["NULL|NULL"]),
        sql("SELECT '{\"a\":1,\"a\":2}' IS JSON WITH UNIQUE KEYS, '{\"a\":1,\"a\":2}' IS JSON OBJECT, '{\"a\":1}'::jsonb IS JSON OBJECT, '[1]' IS NOT JSON ARRAY")
            .returns(&["f|t|t|f"]),
        sql("SELECT count(*) FROM (VALUES ('1'),('x'),(NULL)) t(v) WHERE v IS JSON")
            .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
