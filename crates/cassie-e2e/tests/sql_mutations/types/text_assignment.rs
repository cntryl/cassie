//! A value of another type that is assigned to a character column is stored as
//! its text (#2248, PostgreSQL 18.6). Text is still not assigned to a number.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn text(value: &str) -> Value {
    Value::String(value.to_string())
}

/// Rows of a key and the text stored for it.
fn stored(rows: &[(&str, &str)]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|(key, value)| vec![text(key), text(value)])
        .collect()
}

fn run(fixture: &SqlFixture, statements: &[&str]) {
    for sql in statements {
        if let Err(error) = fixture.execute(sql) {
            panic!("{sql}: {error}");
        }
    }
}

fn sources(label: &str) -> SqlFixture {
    let fixture = sql_fixture(
        label,
        &[
            "CREATE TABLE src (i INT, big BIGINT, b BOOLEAN, f DOUBLE PRECISION, \
             tz TIMESTAMPTZ, a INT[], j JSONB)",
            "INSERT INTO src VALUES (7, 9000000000, FALSE, 1e20, '2024-01-01 10:00+00', \
             '{1,2}', '{\"b\":1,\"a\":2}')",
            "CREATE TABLE out (k TEXT, n TEXT)",
        ],
    );
    run(&fixture, &["SET timezone = 'Europe/Berlin'"]);
    fixture
}

#[test]
fn should_store_a_number_or_a_boolean_in_a_text_column() {
    // Arrange
    let fixture = sql_fixture(
        "text-assignment-issue",
        &[
            "CREATE TABLE lg (n TEXT, v VARCHAR(10), s INT)",
            "INSERT INTO lg VALUES ('a', 'b', 1)",
        ],
    );

    // Act
    run(
        &fixture,
        &[
            "INSERT INTO lg (n) VALUES (5)",
            "INSERT INTO lg (n) VALUES (true)",
            "INSERT INTO lg (n) SELECT s FROM lg WHERE s = 1",
            "UPDATE lg SET v = s + 1 WHERE s = 1",
        ],
    );
    let rows = fixture.rows("SELECT n, v, s FROM lg ORDER BY n");

    // Assert
    assert_eq!(
        rows,
        vec![
            vec![text("1"), Value::Null, Value::Null],
            vec![text("5"), Value::Null, Value::Null],
            vec![text("a"), text("2"), Value::Int64(1)],
            vec![text("true"), Value::Null, Value::Null],
        ]
    );
}

#[test]
fn should_store_a_selected_value_as_its_text() {
    // Arrange
    let fixture = sources("text-assignment-select");

    // Act
    run(
        &fixture,
        &[
            "INSERT INTO out SELECT 'a', a FROM src",
            "INSERT INTO out SELECT 'b', b FROM src",
            "INSERT INTO out SELECT 'big', big FROM src",
            "INSERT INTO out SELECT 'count', count(*) FROM src",
            "INSERT INTO out SELECT 'expr', i * 2 FROM src",
            "INSERT INTO out SELECT 'f', f FROM src",
            "INSERT INTO out SELECT 'i', i FROM src",
            "INSERT INTO out SELECT 'j', j FROM src",
            "INSERT INTO out SELECT 'tz', tz FROM src",
        ],
    );
    let rows = fixture.rows("SELECT k, n FROM out ORDER BY k");

    // Assert
    assert_eq!(
        rows,
        stored(&[
            ("a", "{1,2}"),
            ("b", "false"),
            ("big", "9000000000"),
            ("count", "1"),
            ("expr", "14"),
            ("f", "1e+20"),
            ("i", "7"),
            ("j", "{\"a\": 2, \"b\": 1}"),
            ("tz", "2024-01-01 11:00:00+01"),
        ])
    );
}

#[test]
fn should_store_a_listed_value_as_its_text() {
    // Arrange
    let fixture = sources("text-assignment-values");

    // Act
    run(
        &fixture,
        &[
            "INSERT INTO out VALUES ('array', ARRAY[true, false]), ('bool', 1 = 1), \
           ('char', 'ab'::char(4)), ('float', 0.5::float8), ('int', 1 + 2), \
           ('json', '{\"b\":1,\"a\":2}'::jsonb), \
           ('tz', TIMESTAMPTZ '2024-01-01 10:00+00')",
        ],
    );
    let rows = fixture.rows("SELECT k, n FROM out ORDER BY k");

    // Assert
    assert_eq!(
        rows,
        stored(&[
            ("array", "{t,f}"),
            ("bool", "true"),
            ("char", "ab"),
            ("float", "0.5"),
            ("int", "3"),
            ("json", "{\"a\": 2, \"b\": 1}"),
            ("tz", "2024-01-01 11:00:00+01"),
        ])
    );
}

#[test]
fn should_store_an_updated_value_as_its_text() {
    // Arrange
    let fixture = sources("text-assignment-update");
    run(&fixture, &["INSERT INTO out VALUES ('u', 'x')"]);
    let updates = [
        "UPDATE out SET n = abs(-4)",
        "UPDATE out SET n = (SELECT count(*) FROM src)",
        "UPDATE out SET n = src.i FROM src",
        "UPDATE out SET n = src.f FROM src",
    ];

    // Act
    let found = updates.map(|sql| {
        run(&fixture, &[sql]);
        fixture.rows("SELECT n FROM out")
    });

    // Assert
    let expected = ["4", "1", "7", "1e+20"].map(|value| vec![vec![text(value)]]);
    assert_eq!(found, expected);
}

#[test]
fn should_store_an_upserted_or_merged_value_as_its_text() {
    // Arrange
    let fixture = sql_fixture(
        "text-assignment-upsert",
        &[
            "CREATE TABLE n (id INT PRIMARY KEY, n TEXT)",
            "INSERT INTO n VALUES (1, 'x'), (2, 'x')",
        ],
    );

    // Act
    run(
        &fixture,
        &[
            "INSERT INTO n VALUES (1, 'y') ON CONFLICT (id) DO UPDATE SET n = EXCLUDED.id + 100",
            "INSERT INTO n VALUES (2, 'y') ON CONFLICT (id) DO UPDATE SET n = TRUE",
            "MERGE INTO n USING (VALUES (3, 5), (4, 6)) AS s(k, x) ON n.id = s.k \
             WHEN NOT MATCHED THEN INSERT (id, n) VALUES (s.k, s.x)",
            "MERGE INTO n USING (VALUES (4, 8)) AS s(k, x) ON n.id = s.k \
             WHEN MATCHED THEN UPDATE SET n = s.x",
        ],
    );
    let rows = fixture.rows("SELECT n FROM n ORDER BY id");

    // Assert
    let expected = ["101", "true", "5", "8"].map(|value| vec![text(value)]);
    assert_eq!(rows, expected);
}

#[test]
fn should_store_a_parameter_of_another_type_as_its_text() {
    // Arrange
    let fixture = sql_fixture(
        "text-assignment-parameters",
        &["CREATE TABLE p (id INT PRIMARY KEY, n TEXT)"],
    );
    let insert = |id: i64, value: Value| {
        fixture.cassie.execute_sql(
            &fixture.session,
            "INSERT INTO p (id, n) VALUES ($1, $2)",
            vec![Value::Int64(id), value],
        )
    };

    // Act
    let results = [
        insert(1, Value::Int64(5)),
        insert(2, Value::Bool(true)),
        insert(3, Value::Float64(2.5)),
        fixture.cassie.execute_sql(
            &fixture.session,
            "UPDATE p SET n = $1 WHERE id = 1",
            vec![Value::Int64(6)],
        ),
    ];
    let rows = fixture.rows("SELECT n FROM p ORDER BY id");

    // Assert
    for result in results {
        result.expect("a parameter is assigned to a text column");
    }
    let expected = ["6", "true", "2.5"].map(|value| vec![text(value)]);
    assert_eq!(rows, expected);
}

#[test]
fn should_check_the_length_of_a_number_that_is_stored_as_text() {
    // Arrange
    let fixture = sql_fixture(
        "text-assignment-length",
        &["CREATE TABLE short (v VARCHAR(2))"],
    );

    // Act
    let fitting = fixture.execute("INSERT INTO short VALUES (12)");
    let long = fixture.error("INSERT INTO short VALUES (123)");
    let rows = fixture.rows("SELECT v FROM short");

    // Assert
    fitting.expect("two digits fit");
    assert_eq!(long.sql_state(), "22001");
    assert_eq!(rows, vec![vec![text("12")]]);
}

#[test]
fn should_refuse_text_that_is_assigned_to_a_number() {
    // Arrange
    let fixture = sql_fixture(
        "text-assignment-refused",
        &[
            "CREATE TABLE num (id INT, j INT, f DOUBLE PRECISION, x TEXT)",
            "INSERT INTO num (id, x) VALUES (1, '5')",
        ],
    );
    let statements = [
        "INSERT INTO num (id, j) VALUES (2, '5'::text)",
        "INSERT INTO num (id, j) VALUES (2, CAST('5' AS VARCHAR))",
        "INSERT INTO num (id, j) SELECT 3, x FROM num",
        "UPDATE num SET j = x",
        "UPDATE num SET f = x",
    ];

    // Act
    let errors = statements.map(|sql| fixture.error(sql));
    let rows = fixture.rows("SELECT id, j FROM num");

    // Assert
    for (sql, error) in statements.iter().zip(&errors) {
        assert_eq!(error.sql_state(), "42804", "{sql}: {error}");
    }
    assert_eq!(rows, vec![vec![Value::Int64(1), Value::Null]]);
}

#[test]
fn should_keep_assigning_a_plain_literal_to_a_number() {
    // Arrange
    let fixture = sql_fixture(
        "text-assignment-literal",
        &[
            "CREATE TABLE num (id INT, j INT)",
            "INSERT INTO num VALUES (1, 1)",
        ],
    );

    // Act
    run(
        &fixture,
        &[
            "UPDATE num SET j = '7' WHERE id = 1",
            "INSERT INTO num VALUES (4, '8')",
        ],
    );
    let rows = fixture.rows("SELECT j FROM num ORDER BY id");

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(7)], vec![Value::Int64(8)]]);
}

#[test]
fn should_assign_a_plain_literal_in_a_conflict_update() {
    // Arrange
    let fixture = sql_fixture(
        "text-assignment-conflict-literal",
        &[
            "CREATE TABLE num (id INT PRIMARY KEY, j INT, a INT[])",
            "INSERT INTO num (id, j) VALUES (1, 1)",
        ],
    );

    // Act
    run(
        &fixture,
        &["INSERT INTO num (id) VALUES (1) \
           ON CONFLICT (id) DO UPDATE SET j = '7', a = '{1,2}'"],
    );
    let rows = fixture.rows("SELECT j, a::text FROM num");

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(7), text("{1,2}")]]);
}

fn documents(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE src (j JSONB)",
            "INSERT INTO src VALUES ('{\"a\": {\"k\": 1}, \"s\": \"x\"}')",
            "CREATE TABLE out (k INT PRIMARY KEY, n TEXT)",
            "INSERT INTO out VALUES (1, 'o')",
        ],
    )
}

#[test]
fn should_store_a_computed_document_as_its_text() {
    // Arrange
    let fixture = documents("text-assignment-document");
    let writes = [
        "UPDATE out SET n = coalesce(src.j -> 'a', '{}'::jsonb) FROM src",
        "UPDATE out SET n = (SELECT j -> 'a' FROM src)",
        "UPDATE out SET n = (SELECT j -> 's' FROM src)",
        "UPDATE out SET n = CASE WHEN k = 1 THEN '[1,2]'::jsonb END",
        "INSERT INTO out VALUES (1, 'x') ON CONFLICT (k) DO UPDATE \
         SET n = (SELECT j - 's' FROM src)",
        "UPDATE out SET n = src.j -> 's' FROM src",
        "UPDATE out SET n = to_jsonb('5'::text)",
    ];

    // Act
    let found = writes.map(|sql| {
        run(&fixture, &[sql]);
        fixture.rows("SELECT n FROM out")
    });

    // Assert
    let expected = [
        "{\"k\": 1}",
        "{\"k\": 1}",
        "\"x\"",
        "[1, 2]",
        "{\"a\": {\"k\": 1}}",
        "\"x\"",
        "\"5\"",
    ]
    .map(|value| vec![vec![text(value)]]);
    assert_eq!(found, expected);
}

#[test]
fn should_cast_a_computed_document_to_its_text() {
    // Arrange
    let fixture = documents("text-assignment-document-cast");
    let queries = [
        "SELECT coalesce(j -> 'a', '{}'::jsonb)::text FROM src",
        "SELECT (SELECT j -> 's' FROM src)::text",
        "SELECT coalesce(NULL::jsonb, 'null'::jsonb)::text",
        "SELECT (j -> 'a')::text FROM src",
    ];

    // Act
    let found = queries.map(|sql| fixture.rows(sql));

    // Assert
    let expected =
        ["{\"k\": 1}", "\"x\"", "null", "{\"k\": 1}"].map(|value| vec![vec![text(value)]]);
    assert_eq!(found, expected);
}

fn arrays(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE src (a INT[], d DATE[], t TEXT[], b BOOLEAN[], ts TIMESTAMP[], tm TIME[], \
             m NUMERIC, f DOUBLE PRECISION, j JSONB, s SMALLINT, at TIMESTAMP, day DATE, \"Qx\" INT[])",
            "INSERT INTO src VALUES ('{1,2}', '{2026-01-02}', '{a,\"b c\"}', '{t,f}', \
             '{\"2026-01-02 03:04:05\"}', '{01:02:03.5}', 12.50, 1e20, '{\"b\": [1, 2]}', 3, \
             '2026-01-02 03:04:05', '2026-01-02', '{3,4}')",
            "CREATE TABLE out (k INT PRIMARY KEY, n TEXT, na NUMERIC[])",
            "INSERT INTO out (k, n) VALUES (1, 'o')",
        ],
    )
}

#[test]
fn should_store_a_value_of_a_joined_source_as_its_text() {
    // Arrange
    let fixture = arrays("text-assignment-joined");
    let values = [
        ("a", "{1,2}"),
        ("d", "{2026-01-02}"),
        ("t", "{a,\"b c\"}"),
        ("b", "{t,f}"),
        ("ts", "{\"2026-01-02 03:04:05\"}"),
        ("tm", "{01:02:03.5}"),
        ("\"Qx\"", "{3,4}"),
        ("ARRAY[m, 1]", "{12.50,1}"),
        ("ARRAY[src.m, 1]", "{12.50,1}"),
        ("(SELECT ARRAY[m, 1])", "{12.50,1}"),
        ("f", "1e+20"),
        ("j", "{\"b\": [1, 2]}"),
        ("src.a", "{1,2}"),
    ];

    // Act
    let found = values.map(|(value, _)| {
        run(&fixture, &[&format!("UPDATE out SET n = {value} FROM src")]);
        (value, fixture.rows("SELECT n FROM out"))
    });

    // Assert
    let expected = values.map(|(value, stored)| (value, vec![vec![text(stored)]]));
    assert_eq!(found, expected);
}

#[test]
fn should_keep_the_scale_of_a_joined_number_in_an_array() {
    // Arrange
    let fixture = arrays("text-assignment-joined-number");

    // Act
    run(
        &fixture,
        &[
            "UPDATE out SET na = ARRAY[m, 1] FROM src",
            "DELETE FROM out USING src WHERE ARRAY[m, 1] = ARRAY[13, 1]::numeric[]",
        ],
    );
    let rows = fixture.rows("SELECT na::text FROM out");

    // Assert
    assert_eq!(rows, vec![vec![text("{12.50,1}")]]);
}

#[test]
fn should_match_the_elements_of_an_array_of_a_joined_source() {
    // Arrange
    let fixture = arrays("text-assignment-joined-elements");
    let values = [
        (
            "ARRAY[at, day]",
            "{\"2026-01-02 03:04:05\",\"2026-01-02 00:00:00\"}",
        ),
        ("ARRAY[ARRAY[s], ARRAY[1]]", "{{3},{1}}"),
    ];

    // Act
    let found = values.map(|(value, _)| {
        run(
            &fixture,
            &[&format!(
                "UPDATE out SET n = {value} FROM src WHERE {value} IS NOT NULL"
            )],
        );
        (value, fixture.rows("SELECT n FROM out"))
    });

    // Assert
    let expected = values.map(|(value, stored)| (value, vec![vec![text(stored)]]));
    assert_eq!(found, expected);
}

/// The query of the write names the type of a selected `timestamp` or `time` array,
/// whose stored elements are not `PostgreSQL`'s text.
#[test]
fn should_store_a_selected_array_of_times_as_its_text() {
    // Arrange
    let fixture = arrays("text-assignment-times");

    // Act
    run(
        &fixture,
        &[
            "UPDATE out SET (n) = (SELECT ts FROM src)",
            "INSERT INTO out (k, n) SELECT 2, ts FROM src",
            "INSERT INTO out (k, n) SELECT 3, tm FROM src",
            "INSERT INTO out (k, n) SELECT 4, ts::text FROM src",
            "INSERT INTO out (k, n) SELECT 5, d FROM src",
            "INSERT INTO out (k, n) SELECT 6, t FROM src",
        ],
    );
    let rows = fixture.rows("SELECT n FROM out ORDER BY k");

    // Assert
    let expected = [
        "{\"2026-01-02 03:04:05\"}",
        "{\"2026-01-02 03:04:05\"}",
        "{01:02:03.5}",
        "{\"2026-01-02 03:04:05\"}",
        "{2026-01-02}",
        "{a,\"b c\"}",
    ]
    .map(|value| vec![text(value)]);
    assert_eq!(rows, expected);
}

/// `regclass` and `regtype` are held as the number of the object, and their
/// text is its name. An `oid` has no name.
#[test]
fn should_store_the_name_of_a_selected_object_in_a_text_column() {
    // Arrange
    let fixture = arrays("text-assignment-objects");
    let inserts = [
        "INSERT INTO out (k, n) SELECT 2, 'src'::regclass",
        "INSERT INTO out (k, n) SELECT 3, tp FROM (SELECT 'integer'::regtype AS tp) q",
        "INSERT INTO out (k, n) SELECT * FROM (SELECT 4 AS k, 'src'::regclass AS o) q",
        "INSERT INTO out (k, n) SELECT 5, 'integer'::regtype::oid",
        "INSERT INTO out (k, n) WITH q AS (SELECT 'src'::regclass AS o) SELECT 6, o FROM q",
        "WITH q AS (SELECT 'src'::regclass AS o, random()), \
         z AS (INSERT INTO out (k, n) SELECT 7, o FROM q RETURNING k) \
         INSERT INTO out (k, n) SELECT 8, o FROM q",
    ];

    // Act
    run(&fixture, &inserts);
    let rows = fixture.rows("SELECT n FROM out ORDER BY k");

    // Assert
    let expected =
        ["o", "src", "integer", "src", "23", "src", "src", "src"].map(|value| vec![text(value)]);
    assert_eq!(rows, expected);
}

/// A `regtype` value is a number, and only its type tells the name to store.
#[test]
fn should_store_the_name_of_an_object_on_each_path() {
    // Arrange
    let fixture = arrays("text-assignment-objects");
    let names = [
        ("'integer'::regtype", "integer"),
        ("'src'::regclass", "src"),
        ("'public'::regnamespace", "public"),
    ];
    let paths = [
        "INSERT INTO out (k, n) SELECT 2, {v}",
        "UPDATE out SET (n) = (SELECT {v})",
        "MERGE INTO out USING src ON out.k = 1 \
         WHEN MATCHED THEN UPDATE SET (n) = (SELECT {v})",
    ];

    // Act
    let found = paths.map(|path| {
        names.map(|(value, _)| {
            run(
                &fixture,
                &["DELETE FROM out", "INSERT INTO out (k, n) VALUES (1, 'o')"],
            );
            run(&fixture, &[&path.replace("{v}", value)]);
            fixture.rows("SELECT n FROM out ORDER BY k DESC LIMIT 1")
        })
    });
    let refused = [
        "INSERT INTO out (k, n) SELECT 3, ARRAY['integer'::regtype]",
        "UPDATE out SET (n) = (SELECT ARRAY['src'::regclass])",
        "UPDATE out SET n = ARRAY['integer'::regtype]",
        "INSERT INTO out (k, n) VALUES (3, ARRAY['integer'::regtype])",
    ]
    .map(|sql| (sql, fixture.error(sql)));

    // Assert
    let expected = paths.map(|_| names.map(|(_, name)| vec![vec![text(name)]]));
    assert_eq!(found, expected);
    for (sql, error) in &refused {
        assert_eq!(error.sql_state(), "22P02", "{sql}: {error}");
    }
}
