//! Elements of a `JSONB[]` column compare as `JSONB` values (#2093). The
//! expected values are from `PostgreSQL` 18.6.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn documents(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE documents (id INT PRIMARY KEY, v JSONB[])",
            "INSERT INTO documents VALUES (1, ARRAY['{\"a\":1}'::jsonb])",
            "INSERT INTO documents VALUES (2, ARRAY['1'::jsonb, '\"x\"'::jsonb])",
        ],
    )
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

fn ids(fixture: &SqlFixture, sql: &str) -> Vec<Value> {
    fixture.rows(sql).into_iter().flatten().collect()
}

#[test]
fn should_find_rows_by_an_element_of_a_jsonb_array() {
    // Arrange
    let fixture = documents("issue-2093-element-filter");
    let filters = [
        "v[1] = '{\"a\":1}'::jsonb",
        "v[1] = '1.0'::jsonb",
        "v[2] = '\"x\"'::jsonb",
        "v[1] ->> 'a' = '1'",
        "jsonb_typeof(v[1]) = 'number'",
    ];
    let find = |filter: &str| {
        ids(
            &fixture,
            &format!("SELECT id FROM documents WHERE {filter} ORDER BY id"),
        )
    };

    // Act
    let scanned = filters.map(find);
    fixture
        .execute("CREATE INDEX documents_first ON documents ((v[1]))")
        .expect("setup");
    let indexed = filters.map(find);

    // Assert
    let expected = [1, 2, 2, 1, 2].map(|id| vec![Value::Int64(id)]);
    assert_eq!(scanned, expected);
    assert_eq!(indexed, expected);
}

#[test]
fn should_refuse_an_equal_element_under_a_unique_index() {
    // Arrange
    let built_after = documents("issue-2093-unique-after");
    let built_before = documents("issue-2093-unique-before");
    built_before
        .execute("CREATE UNIQUE INDEX documents_first ON documents ((v[1]))")
        .expect("setup");
    built_after
        .execute("INSERT INTO documents VALUES (3, ARRAY['1.0'::jsonb])")
        .expect("setup");
    let duplicates = [
        "INSERT INTO documents VALUES (4, ARRAY['1.0'::jsonb])",
        "INSERT INTO documents VALUES (5, ARRAY['{\"a\":1.0}'::jsonb])",
    ];

    // Act
    let refused = duplicates.map(|sql| built_before.error(sql).to_string());
    let build = built_after
        .error("CREATE UNIQUE INDEX documents_first ON documents ((v[1]))")
        .to_string();

    // Assert
    for error in refused.iter().chain([&build]) {
        assert!(error.contains("unique"), "{error}");
    }
}

#[test]
fn should_compare_jsonb_arrays_by_their_documents() {
    // Arrange
    let fixture = documents("issue-2093-arrays");
    let sql = "SELECT v = ARRAY['{\"a\":1.0}'::jsonb], v @> ARRAY['{\"a\":1.0}'::jsonb], \
               v && ARRAY['{\"a\":1.0}'::jsonb], array_position(v, '{\"a\":1.0}'::jsonb), \
               '{\"a\":1}'::jsonb = ANY(v), \
               ARRAY['{\"a\":1}'::jsonb] = ARRAY['{\"a\":1.0}'::jsonb] \
               FROM documents WHERE id = 1";

    // Act
    let compared = fixture.rows(sql).remove(0);

    // Assert
    assert_eq!(
        compared,
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(true),
            Value::Int64(1),
            Value::Bool(true),
            Value::Bool(true),
        ]
    );
}

#[test]
fn should_keep_each_written_element_a_document() {
    // Arrange
    let fixture = documents("issue-2093-writes");
    fixture
        .execute("CREATE TABLE plain (id INT, v JSON[])")
        .expect("setup");
    let writes = [
        "UPDATE documents SET v[1] = '{\"b\":2}'::jsonb WHERE id = 1",
        "UPDATE documents SET v = array_append(v, '{\"c\":3}'::jsonb) WHERE id = 1",
        "INSERT INTO documents VALUES (3, ARRAY['{\"d\":4}']::jsonb[])",
        "INSERT INTO plain VALUES (1, ARRAY['{\"e\":5}'::json])",
    ];

    // Act
    for sql in writes {
        fixture.execute(sql).expect("setup");
    }
    let kinds = ids(
        &fixture,
        "SELECT jsonb_typeof(v[1]) FROM documents WHERE id <> 2 ORDER BY id",
    );
    let appended = ids(&fixture, "SELECT v[2] ->> 'c' FROM documents WHERE id = 1");
    let plain = ids(&fixture, "SELECT v[1] ->> 'e' FROM plain");

    // Assert
    assert_eq!(kinds, ["object", "object"].map(text));
    assert_eq!(appended, ["3"].map(text));
    assert_eq!(plain, ["5"].map(text));
}

#[test]
fn should_write_jsonb_elements_as_jsonb_in_a_joined_text() {
    // Arrange
    let fixture = documents("issue-2093-joined-text");
    let sql = "SELECT array_to_string(v, ';'), \
               array_to_string(ARRAY['{\"a\":1}'::jsonb], ';') \
               FROM documents WHERE id = 1";

    // Act
    let joined = fixture.rows(sql).remove(0);

    // Assert
    assert_eq!(joined, ["{\"a\": 1}", "{\"a\": 1}"].map(text));
}

#[test]
fn should_find_a_key_computed_from_constant_documents() {
    // Arrange
    let fixture = documents("issue-2093-constant-key");
    let sql = "SELECT id FROM documents \
               WHERE id = array_position(ARRAY['1.0'::jsonb], '1'::jsonb)";

    // Act
    let found = ids(&fixture, sql);

    // Assert
    assert_eq!(found, [Value::Int64(1)]);
}
