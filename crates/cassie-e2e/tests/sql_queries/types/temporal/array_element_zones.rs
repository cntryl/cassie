//! A date or time stored in an array of another date or time type is converted
//! with the session time zone, as a single value is (#2229). The expected texts
//! are those of PostgreSQL 18.6.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn new_york(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "SET TIME ZONE 'America/New_York'",
            "CREATE TABLE zoned \
             (id INT PRIMARY KEY, a TIMESTAMPTZ[], n TIMESTAMP[], d DATE[], t TIMESTAMPTZ)",
            "CREATE TABLE local_only (id INT PRIMARY KEY, a TIMESTAMP[])",
            "INSERT INTO local_only VALUES \
             (30, '{2026-01-01 00:00:00}'), (31, '{2026-07-01 00:00:00,NULL}')",
        ],
    )
}

fn run(fixture: &SqlFixture, statements: &[&str]) {
    for sql in statements {
        if let Err(error) = fixture.execute(sql) {
            panic!("statement failed: {sql}: {error}");
        }
    }
}

/// The cells of the rows of `sql`, row after row.
fn texts(fixture: &SqlFixture, sql: &str) -> Vec<String> {
    fixture
        .rows(sql)
        .into_iter()
        .flatten()
        .map(|value| match value {
            Value::String(text) => text,
            Value::Null => "NULL".to_string(),
            other => format!("{other:?}"),
        })
        .collect()
}

const MIDNIGHT: &str = r#"{"2026-01-01 00:00:00-05"}"#;
const SUMMER: &str = r#"{"2026-07-01 00:00:00-04",NULL}"#;

#[test]
fn should_store_the_timestamps_of_an_array_constructor_in_the_session_zone() {
    // Arrange
    let fixture = new_york("issue-2229-constructor");
    let inserts = [
        "INSERT INTO zoned (id, a) VALUES \
         (1, ARRAY[TIMESTAMP '2026-01-01 00:00:00']), \
         (2, ARRAY[DATE '2026-01-01', NULL]), \
         (3, ARRAY[ARRAY[TIMESTAMP '2026-01-01 00:00:00'], \
                   ARRAY[TIMESTAMP '2026-07-01 00:00:00']]), \
         (4, ARRAY[TIMESTAMP '2026-03-08 02:30:00']), \
         (5, CASE WHEN true THEN ARRAY[TIMESTAMP '2026-01-01 00:00:00'] END)",
        "INSERT INTO zoned (id, a, t) VALUES \
         (6, ARRAY[TIMESTAMP '2026-01-01 00:00:00'], TIMESTAMP '2026-01-01 00:00:00')",
    ];

    // Act
    run(&fixture, &inserts);
    let stored = texts(
        &fixture,
        "SELECT CAST(a AS TEXT) FROM zoned WHERE id < 6 ORDER BY id",
    );
    let equal = fixture.rows("SELECT a[1] = t FROM zoned WHERE id = 6");

    // Assert
    assert_eq!(
        stored,
        [
            MIDNIGHT,
            r#"{"2026-01-01 00:00:00-05",NULL}"#,
            r#"{{"2026-01-01 00:00:00-05"},{"2026-07-01 00:00:00-04"}}"#,
            r#"{"2026-03-08 03:30:00-04"}"#,
            MIDNIGHT,
        ]
    );
    assert_eq!(equal, vec![vec![Value::Bool(true)]]);
}

#[test]
fn should_convert_the_elements_of_a_cast_array_in_the_session_zone() {
    // Arrange
    let fixture = new_york("issue-2229-cast");

    // Act
    let written = texts(
        &fixture,
        "SELECT CAST(ARRAY[TIMESTAMP '2026-07-01 00:00:00']::timestamptz[] AS TEXT), \
         CAST('{2026-01-01 00:00:00}'::timestamp[]::timestamptz[] AS TEXT), \
         CAST(CAST(ARRAY[DATE '2026-03-01'] AS TIMESTAMPTZ[]) AS TEXT)",
    );
    let columns = texts(
        &fixture,
        "SELECT CAST(a::timestamptz[] AS TEXT) FROM local_only ORDER BY id",
    );
    let wall_clock = texts(
        &fixture,
        "SELECT CAST(ARRAY[TIMESTAMPTZ '2026-01-01 03:00:00+00']::timestamp[] AS TEXT), \
         CAST(ARRAY[TIMESTAMPTZ '2026-01-01 03:00:00+00']::date[] AS TEXT), \
         CAST('{2026-01-01 23:00:00}'::timestamp[]::date[] AS TEXT)",
    );
    let empty = texts(
        &fixture,
        "SELECT CAST(ARRAY[]::timestamp[]::timestamptz[] AS TEXT), \
         CAST(ARRAY[NULL]::timestamp[]::timestamptz[] AS TEXT)",
    );

    // Assert
    assert_eq!(
        written,
        [
            r#"{"2026-07-01 00:00:00-04"}"#,
            MIDNIGHT,
            r#"{"2026-03-01 00:00:00-05"}"#,
        ]
    );
    assert_eq!(columns, [MIDNIGHT, SUMMER]);
    assert_eq!(
        wall_clock,
        [r#"{"2025-12-31 22:00:00"}"#, "{2025-12-31}", "{2026-01-01}",]
    );
    assert_eq!(empty, ["{}", "{NULL}"]);
}

#[test]
fn should_convert_the_array_elements_of_inserted_query_rows() {
    // Arrange
    let fixture = new_york("issue-2229-insert-select");
    let inserts = [
        "INSERT INTO zoned (id, a) SELECT 10, ARRAY[TIMESTAMP '2026-01-01 12:00:00']",
        "INSERT INTO zoned (id, a) SELECT id, a FROM local_only WHERE id = 30",
        "INSERT INTO zoned (id, a) SELECT * FROM local_only WHERE id = 31",
        "INSERT INTO zoned (id, a) SELECT id + 10, a FROM local_only WHERE id = 30 \
         UNION ALL SELECT 41, ARRAY[TIMESTAMP '2026-01-05 00:00:00']",
    ];

    // Act
    run(&fixture, &inserts);
    let stored = texts(&fixture, "SELECT CAST(a AS TEXT) FROM zoned ORDER BY id");

    // Assert
    assert_eq!(
        stored,
        [
            r#"{"2026-01-01 12:00:00-05"}"#,
            MIDNIGHT,
            SUMMER,
            MIDNIGHT,
            r#"{"2026-01-05 00:00:00-05"}"#,
        ]
    );
}

#[test]
fn should_convert_the_array_elements_that_an_update_assigns() {
    // Arrange
    let fixture = new_york("issue-2229-update");
    run(
        &fixture,
        &["INSERT INTO zoned (id, n) VALUES \
           (1, '{2026-01-02 00:00:00}'), (30, NULL), (31, NULL)"],
    );
    let first = "SELECT CAST(a AS TEXT) FROM zoned WHERE id = 1";

    // Act
    run(&fixture, &["UPDATE zoned SET a = n WHERE id = 1"]);
    let from_column = texts(&fixture, first);
    run(
        &fixture,
        &["UPDATE zoned SET a = ARRAY[TIMESTAMP '2026-02-01 00:00:00'] WHERE id = 1"],
    );
    let from_constructor = texts(&fixture, first);
    run(
        &fixture,
        &["UPDATE zoned SET a = local_only.a FROM local_only WHERE local_only.id = zoned.id"],
    );
    let joined = texts(
        &fixture,
        "SELECT CAST(a AS TEXT) FROM zoned WHERE id > 1 ORDER BY id",
    );

    // Assert
    assert_eq!(from_column, [r#"{"2026-01-02 00:00:00-05"}"#]);
    assert_eq!(from_constructor, [r#"{"2026-02-01 00:00:00-05"}"#]);
    assert_eq!(joined, [MIDNIGHT, SUMMER]);
}

#[test]
fn should_convert_the_array_elements_that_an_upsert_or_a_merge_writes() {
    // Arrange
    let fixture = new_york("issue-2229-upsert");
    run(&fixture, &["INSERT INTO zoned (id) VALUES (1)"]);
    let merged = "SELECT CAST(a AS TEXT) FROM zoned WHERE id > 100 ORDER BY id";

    // Act
    run(
        &fixture,
        &["INSERT INTO zoned (id) VALUES (1) ON CONFLICT (id) \
           DO UPDATE SET a = ARRAY[TIMESTAMP '2026-04-02 00:00:00']"],
    );
    let upserted = texts(&fixture, "SELECT CAST(a AS TEXT) FROM zoned WHERE id = 1");
    run(
        &fixture,
        &[
            "MERGE INTO zoned USING local_only ON zoned.id = local_only.id + 100 \
           WHEN NOT MATCHED THEN INSERT (id, a) VALUES (local_only.id + 100, local_only.a)",
        ],
    );
    let inserted = texts(&fixture, merged);
    run(
        &fixture,
        &[
            "MERGE INTO zoned USING local_only ON zoned.id = local_only.id + 100 \
           WHEN MATCHED THEN UPDATE SET a = ARRAY[TIMESTAMP '2026-05-05 00:00:00']",
        ],
    );
    let updated = texts(&fixture, merged);

    // Assert
    assert_eq!(upserted, [r#"{"2026-04-02 00:00:00-04"}"#]);
    assert_eq!(inserted, [MIDNIGHT, SUMMER]);
    assert_eq!(updated, [r#"{"2026-05-05 00:00:00-04"}"#; 2]);
}

#[test]
fn should_convert_one_element_or_slice_that_an_update_assigns() {
    // Arrange
    let fixture = new_york("issue-2229-element");
    run(
        &fixture,
        &["INSERT INTO zoned (id, a, n, d) VALUES \
           (1, '{2026-01-01 00:00:00}', '{2026-01-01 00:00:00}', '{2026-01-01}')"],
    );

    // Act
    run(
        &fixture,
        &[
            "UPDATE zoned SET a[2] = TIMESTAMP '2026-02-02 00:00:00' WHERE id = 1",
            "UPDATE zoned SET a[3] = DATE '2026-02-03', \
             n[2] = TIMESTAMPTZ '2026-01-07 03:00:00+00', \
             d[2] = TIMESTAMPTZ '2026-01-07 03:00:00+00' WHERE id = 1",
        ],
    );
    let elements = texts(
        &fixture,
        "SELECT CAST(a AS TEXT), CAST(n AS TEXT), CAST(d AS TEXT) FROM zoned",
    );
    run(
        &fixture,
        &["UPDATE zoned SET a[1:2] = \
           ARRAY[TIMESTAMP '2026-03-01 00:00:00', TIMESTAMP '2026-03-02 00:00:00'] WHERE id = 1"],
    );
    let slice = texts(&fixture, "SELECT CAST(a AS TEXT) FROM zoned");

    // Assert
    assert_eq!(
        elements,
        [
            r#"{"2026-01-01 00:00:00-05","2026-02-02 00:00:00-05","2026-02-03 00:00:00-05"}"#,
            r#"{"2026-01-01 00:00:00","2026-01-06 22:00:00"}"#,
            "{2026-01-01,2026-01-06}",
        ]
    );
    assert_eq!(
        slice,
        [r#"{"2026-03-01 00:00:00-05","2026-03-02 00:00:00-05","2026-02-03 00:00:00-05"}"#]
    );
}

#[test]
fn should_convert_a_value_appended_to_an_array_of_another_time_type() {
    // Arrange
    let fixture = new_york("issue-2229-append");
    run(
        &fixture,
        &["INSERT INTO zoned (id, a) VALUES (1, '{2026-01-01 00:00:00}')"],
    );
    let appends = [
        "UPDATE zoned SET a = a || TIMESTAMP '2026-02-03 00:00:00' WHERE id = 1",
        "UPDATE zoned SET a = a || ARRAY[TIMESTAMP '2026-02-04 00:00:00'] WHERE id = 1",
        "UPDATE zoned SET a = array_append(a, DATE '2026-02-05') WHERE id = 1",
        "UPDATE zoned SET a = array_prepend(TIMESTAMP '2026-02-06 00:00:00', a) WHERE id = 1",
        "UPDATE zoned SET a = array_cat(a, ARRAY[TIMESTAMP '2026-02-07 00:00:00']) WHERE id = 1",
    ];

    // Act
    run(&fixture, &appends);
    let stored = texts(&fixture, "SELECT CAST(a AS TEXT) FROM zoned");
    let selected = texts(
        &fixture,
        "SELECT CAST(ARRAY[TIMESTAMP '2026-01-02 00:00:00'] \
                     || TIMESTAMPTZ '2026-01-01 05:00:00+00' AS TEXT), \
         CAST(TIMESTAMP '2026-02-01 00:00:00' \
              || ARRAY[TIMESTAMPTZ '2026-01-01 00:00:00'] AS TEXT)",
    );

    // Assert
    assert_eq!(
        stored,
        [
            r#"{"2026-02-06 00:00:00-05","2026-01-01 00:00:00-05","2026-02-03 00:00:00-05","2026-02-04 00:00:00-05","2026-02-05 00:00:00-05","2026-02-07 00:00:00-05"}"#
        ]
    );
    assert_eq!(
        selected,
        [
            r#"{"2026-01-02 00:00:00-05","2026-01-01 00:00:00-05"}"#,
            r#"{"2026-02-01 00:00:00-05","2026-01-01 00:00:00-05"}"#,
        ]
    );
}

#[test]
fn should_store_the_wall_clock_times_of_instants_in_an_array_without_a_zone() {
    // Arrange
    let fixture = new_york("issue-2229-wall-clock");
    run(
        &fixture,
        &[
            "INSERT INTO zoned (id, a) VALUES (1, '{2026-01-01 03:00:00+00,NULL}')",
            "CREATE TABLE altered (id INT, a TIMESTAMP[], b TIMESTAMPTZ[])",
            "INSERT INTO altered VALUES \
             (1, '{2026-01-01 00:00:00}', '{2026-01-01 03:00:00+00}')",
        ],
    );

    // Act
    run(
        &fixture,
        &[
            "UPDATE zoned SET n = a, d = a WHERE id = 1",
            "ALTER TABLE altered ALTER COLUMN a TYPE TIMESTAMPTZ[] USING a",
            "ALTER TABLE altered ALTER COLUMN b TYPE TIMESTAMP[] USING b",
        ],
    );
    let assigned = texts(
        &fixture,
        "SELECT CAST(n AS TEXT), CAST(d AS TEXT) FROM zoned",
    );
    let altered = texts(
        &fixture,
        "SELECT CAST(a AS TEXT), CAST(b AS TEXT) FROM altered",
    );

    // Assert
    assert_eq!(
        assigned,
        [r#"{"2025-12-31 22:00:00",NULL}"#, "{2025-12-31,NULL}"]
    );
    assert_eq!(altered, [MIDNIGHT, r#"{"2025-12-31 22:00:00"}"#]);
}

#[test]
fn should_store_the_text_elements_of_an_array_in_the_session_zone() {
    // Arrange
    let fixture = new_york("issue-2229-text");
    let inserts = [
        "INSERT INTO zoned (id, a) VALUES (1, ARRAY['2026-01-01 00:00:00'])",
        "INSERT INTO zoned (id, a) VALUES (2, '{2026-01-01 00:00:00}')",
    ];

    // Act
    run(&fixture, &inserts);
    let stored = texts(&fixture, "SELECT CAST(a AS TEXT) FROM zoned ORDER BY id");

    // Assert
    assert_eq!(stored, [MIDNIGHT, MIDNIGHT]);
}

#[test]
fn should_return_the_written_instants_of_an_array_in_the_session_zone() {
    // Arrange
    let fixture = new_york("issue-2229-returning");
    let instant = "TIMESTAMPTZ '2026-01-01 05:00:00+00'";
    let returned = "RETURNING CAST(a AS TEXT), CAST(a[1] AS TEXT)";
    let one = [MIDNIGHT, "2026-01-01 00:00:00-05"];
    let writes = [
        format!("INSERT INTO zoned (id, a) VALUES (1, ARRAY[{instant}]) {returned}"),
        format!("INSERT INTO zoned (id, a) VALUES (2, '{{2026-01-01 05:00:00+00}}') {returned}"),
        format!("INSERT INTO zoned (id, a) VALUES (3, ARRAY[DATE '2026-01-01']) {returned}"),
        format!("UPDATE zoned SET a = ARRAY[{instant}] WHERE id = 1 {returned}"),
        format!("UPDATE zoned SET a[1] = {instant} WHERE id = 2 {returned}"),
        format!(
            "INSERT INTO zoned (id, a) VALUES (3, ARRAY[{instant}]) \
             ON CONFLICT (id) DO UPDATE SET a = EXCLUDED.a {returned}"
        ),
        format!("DELETE FROM zoned WHERE id = 3 {returned}"),
    ];

    // Act
    let results = writes.each_ref().map(|sql| texts(&fixture, sql));
    let copied = texts(
        &fixture,
        "WITH w AS (UPDATE zoned SET a = a || TIMESTAMPTZ '2026-07-01 04:00:00+00' \
         WHERE id = 1 RETURNING a) SELECT CAST(a AS TEXT) FROM w",
    );
    let clock = texts(
        &fixture,
        "INSERT INTO local_only VALUES (40, ARRAY[TIMESTAMP '2026-01-01 05:00:00']) \
         RETURNING CAST(a AS TEXT)",
    );

    // Assert
    for (sql, result) in writes.iter().zip(&results) {
        assert_eq!(result, &one, "{sql}");
    }
    assert_eq!(
        copied,
        [r#"{"2026-01-01 00:00:00-05","2026-07-01 00:00:00-04"}"#]
    );
    assert_eq!(clock, [r#"{"2026-01-01 05:00:00"}"#]);
}

#[test]
fn should_resolve_mixed_timestamp_array_elements_in_the_session_zone() {
    // Arrange
    let fixture = sql_fixture("issue-2276-mixed-timestamp-array", &[]);
    fixture.execute("SET TIME ZONE 'UTC'").expect("set UTC");

    // Act
    let result = fixture.rows(
        "SELECT ARRAY[TIMESTAMP '2024-01-01', \
                       TIMESTAMPTZ '2024-01-01 00:00+00']::text, \
                pg_typeof(ARRAY[TIMESTAMP '2024-01-01', \
                                TIMESTAMPTZ '2024-01-01 00:00+00'])::text",
    );

    // Assert
    assert_eq!(
        result,
        vec![vec![
            Value::String(
                "{\"2024-01-01 00:00:00+00\",\"2024-01-01 00:00:00+00}\"".to_owned()
            ),
            Value::String("timestamp with time zone[]".to_owned()),
        ]]
    );
}
