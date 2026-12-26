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
