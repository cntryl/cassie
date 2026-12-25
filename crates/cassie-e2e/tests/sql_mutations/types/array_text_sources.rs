//! `ARRAY[...]` of the columns of a write's source, stored in a character column
//! (#2248, `PostgreSQL` 18.6). The elements take their common type first, on every
//! path from the source to the column.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

/// One stored row for each path. `n` and `f` are text in `acc` and numbers in
/// `src`.
fn sources(label: &str) -> SqlFixture {
    let fixture = sql_fixture(
        label,
        &[
            "CREATE TYPE mood AS ENUM ('sad', 'so so')",
            "CREATE TABLE src (id INT PRIMARY KEY, b BOOLEAN, i INT, big BIGINT, n NUMERIC, \
             f DOUBLE PRECISION, r REAL, ch CHAR(5), vc VARCHAR(10), d DATE, tm TIME, ttz TIMETZ, \
             ts TIMESTAMP, tz TIMESTAMPTZ, iv INTERVAL, u UUID, ba BYTEA, j JSONB, e mood)",
            "INSERT INTO src VALUES (1, TRUE, 42, 5000000000, 1.50, 0.1, 1.5, 'ab', 'v,w', \
             '2026-01-02', '03:04:05', '03:04:05+00', '2026-01-02 03:04:05', \
             '2026-01-02 03:04:05+00', '1 day', '00000000-0000-0000-0000-0000000000aa', \
             '\\x00ff', '{\"k\":1}', 'so so')",
            "CREATE TABLE doc (id INT PRIMARY KEY, txt TEXT, lim VARCHAR(9), pad CHAR(12), \
             flag BOOLEAN)",
            "INSERT INTO doc VALUES (1, 'o', 'o', 'o', TRUE)",
            "CREATE TABLE acc (id INT PRIMARY KEY, n TEXT, f TEXT, nums NUMERIC[], \
             waits INTERVAL[], txt TEXT)",
            "INSERT INTO acc (id, n) VALUES (1, 'o')",
        ],
    );
    fixture
        .execute("SET timezone = 'UTC'")
        .expect("set the time zone");
    fixture
}

/// The first column of the first row that `query` returns, or the state of the
/// error of `write`.
fn outcome(fixture: &SqlFixture, write: &str, query: &str) -> String {
    if let Err(error) = fixture.execute(write) {
        return format!("error {}", error.sql_state());
    }
    match &fixture.rows(query)[0][0] {
        Value::String(text) => text.clone(),
        other => format!("{other:?}"),
    }
}

fn owned<const N: usize>(pairs: [(&str, &str); N]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(value, stored)| ((*value).to_owned(), (*stored).to_owned()))
        .collect()
}

#[test]
fn should_store_an_array_of_merged_columns_as_its_text() {
    // Arrange
    let fixture = sources("array-text-merge");
    let values = [
        (
            "ARRAY[tz, d]",
            "{\"2026-01-02 03:04:05+00\",\"2026-01-02 00:00:00+00\"}",
        ),
        (
            "ARRAY[src.d, src.tz]",
            "{\"2026-01-02 00:00:00+00\",\"2026-01-02 03:04:05+00\"}",
        ),
        ("ARRAY[ts]", "{\"2026-01-02 03:04:05\"}"),
        ("ARRAY[tm, ttz]", "{03:04:05+00,03:04:05+00}"),
        (
            "ARRAY[ARRAY[d], ARRAY[tz]]",
            "{{\"2026-01-02 00:00:00+00\"},{\"2026-01-02 03:04:05+00\"}}",
        ),
        (
            "ARRAY[tz, '2026-05-06 00:00+00']",
            "{\"2026-01-02 03:04:05+00\",\"2026-05-06 00:00:00+00\"}",
        ),
        ("ARRAY[ch]", "{\"ab   \"}"),
        ("ARRAY[ch, NULL]", "{\"ab   \",NULL}"),
        ("ARRAY[vc, ch]", "{\"v,w\",ab}"),
        ("ARRAY[n, f]", "{1.5,0.1}"),
        ("ARRAY[f, n]", "{0.1,1.5}"),
        ("ARRAY[n, i]", "{1.50,42}"),
        ("ARRAY[n, 2.5::float8]", "{1.5,2.5}"),
        ("ARRAY[ARRAY[n], ARRAY[f]]", "{{1.5},{0.1}}"),
        ("(ARRAY[n, f])[1]", "1.5"),
        ("ARRAY[big, r]", "{5e+09,1.5}"),
        ("ARRAY[b, NULL]", "{t,NULL}"),
        (
            "ARRAY[u, '00000000-0000-0000-0000-0000000000BB']",
            "{00000000-0000-0000-0000-0000000000aa,00000000-0000-0000-0000-0000000000bb}",
        ),
        ("ARRAY[ba]", "{\"\\\\x00ff\"}"),
        ("ARRAY[j, '[1,2]']", "{\"{\\\"k\\\": 1}\",\"[1, 2]\"}"),
        ("ARRAY[e]", "{\"so so\"}"),
    ];

    // Act
    let found = values
        .iter()
        .map(|(value, _)| {
            let write = format!(
                "MERGE INTO doc USING src ON doc.id = src.id \
                 WHEN MATCHED THEN UPDATE SET txt = {value}"
            );
            let stored = outcome(&fixture, &write, "SELECT txt FROM doc");
            ((*value).to_owned(), stored)
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(found, owned(values));
}

/// Writes `value`, whose columns are all named with their table, to `doc.txt`.
const PATHS: [(&str, &str); 11] = [
    (
        "derived table",
        "UPDATE doc SET txt = q.v FROM (SELECT id AS k, {value} AS v FROM src) q \
         WHERE q.k = doc.id",
    ),
    (
        "WITH query",
        "WITH q AS (SELECT id AS k, {value} AS v FROM src) \
         UPDATE doc SET txt = v FROM q WHERE k = doc.id",
    ),
    (
        "UNION",
        "UPDATE doc SET txt = q.v FROM (SELECT 2 AS k, NULL AS v UNION ALL \
         SELECT id, {value} FROM src) q WHERE q.k = doc.id",
    ),
    (
        "LATERAL",
        "UPDATE doc SET txt = q.v FROM src, LATERAL (SELECT {value} AS v) q \
         WHERE src.id = doc.id",
    ),
    (
        "row assignment",
        "UPDATE doc SET (txt, lim) = (SELECT {value}, 'o' FROM src WHERE src.id = doc.id)",
    ),
    (
        "RETURNING",
        "WITH q AS (UPDATE src SET i = i RETURNING id AS k, {value} AS v) \
         UPDATE doc SET txt = v FROM q WHERE k = doc.id",
    ),
    (
        "RETURNING of a joined write",
        "WITH q AS (UPDATE doc SET lim = 'o' FROM src WHERE src.id = doc.id \
         RETURNING src.id AS k, {value} AS v) \
         INSERT INTO acc (id, txt) SELECT k + 1, v FROM q",
    ),
    (
        "RETURNING to an upsert",
        "WITH q AS (UPDATE src SET i = i RETURNING id AS k, {value} AS v) \
         INSERT INTO doc (id, txt) SELECT k, v FROM q \
         ON CONFLICT (id) DO UPDATE SET txt = excluded.txt",
    ),
    (
        "merged derived table",
        "MERGE INTO doc USING (SELECT id AS k, {value} AS v FROM src) q ON doc.id = q.k \
         WHEN MATCHED THEN UPDATE SET txt = q.v",
    ),
    (
        "merged WITH query",
        "WITH q AS (SELECT id AS k, {value} AS v FROM src) \
         MERGE INTO doc USING q ON doc.id = q.k WHEN MATCHED THEN UPDATE SET txt = v",
    ),
    (
        "merged row assignment",
        "MERGE INTO doc USING src ON doc.id = src.id \
         WHEN MATCHED THEN UPDATE SET (txt, lim) = (SELECT {value}, 'o')",
    ),
];

#[test]
fn should_store_an_array_as_the_same_text_on_each_path() {
    // Arrange
    let fixture = sources("array-text-paths");
    let values = [
        (
            "ARRAY[src.tz, src.d]",
            "{\"2026-01-02 03:04:05+00\",\"2026-01-02 00:00:00+00\"}",
        ),
        ("ARRAY[src.ch]", "{\"ab   \"}"),
        ("ARRAY[src.n, src.f]", "{1.5,0.1}"),
        ("ARRAY[src.j, '[1,2]']", "{\"{\\\"k\\\": 1}\",\"[1, 2]\"}"),
        ("ARRAY[src.b]", "{t}"),
    ];

    // Act
    let mut found = Vec::new();
    for (path, statement) in PATHS {
        let written = if statement.contains("INTO acc") {
            "SELECT txt FROM acc WHERE id = 2"
        } else {
            "SELECT txt FROM doc"
        };
        for (value, _) in values {
            fixture
                .execute("DELETE FROM acc WHERE id = 2")
                .expect("remove the last row");
            let stored = outcome(&fixture, &statement.replace("{value}", value), written);
            found.push((format!("{path}: {value}"), stored));
        }
    }

    // Assert
    let expected = PATHS
        .iter()
        .flat_map(|(path, _)| {
            values.map(|(value, stored)| (format!("{path}: {value}"), stored.to_owned()))
        })
        .collect::<Vec<_>>();
    assert_eq!(found, expected);
}

#[test]
fn should_check_the_length_of_the_text_of_a_merged_array() {
    // Arrange
    let fixture = sources("array-text-length");
    let cases = [
        ("lim = ARRAY[n, src.f]", "lim", "{1.5,0.1}"),
        ("lim = ARRAY[ch]", "lim", "{\"ab   \"}"),
        ("lim = ARRAY[ch, ch]", "lim", "error 22001"),
        ("pad = ARRAY[n, src.f]", "pad", "{1.5,0.1}"),
        ("pad = ARRAY[ch]", "pad", "{\"ab   \"}"),
        ("pad = ARRAY[ch, ch]", "pad", "error 22001"),
    ];

    // Act
    let found = cases.map(|(assignment, column, _)| {
        let write = format!(
            "MERGE INTO doc USING src ON doc.id = src.id WHEN MATCHED THEN UPDATE SET {assignment}"
        );
        // A `CHAR` column gives its value without the blanks at its end.
        let query = format!("SELECT rtrim({column}) FROM doc");
        (assignment, outcome(&fixture, &write, &query))
    });

    // Assert
    let expected = cases.map(|(assignment, _, stored)| (assignment, stored.to_owned()));
    assert_eq!(found, expected);
}

/// `n` and `f` of a row without a target can only be those of the source.
#[test]
fn should_type_a_merged_insert_by_the_source_alone() {
    // Arrange
    let fixture = sources("array-text-merge-insert");

    // Act
    let numbers = outcome(
        &fixture,
        "MERGE INTO acc USING src ON acc.id = src.id + 1 \
         WHEN NOT MATCHED THEN INSERT (id, nums, txt) \
         VALUES (src.id + 1, ARRAY[n, f], ARRAY[n, f])",
        "SELECT nums::text FROM acc WHERE id = 2",
    );
    let text = fixture.rows("SELECT txt FROM acc WHERE id = 2");

    // Assert
    assert_eq!(numbers, "{1.5,0.1}");
    assert_eq!(text, vec![vec![Value::String("{1.5,0.1}".to_owned())]]);
}

/// A row that is inserted has only the columns of the source, one that no source
/// row matches only those of the target.
#[test]
fn should_type_an_array_in_each_clause_of_a_merge() {
    // Arrange
    let fixture = sources("array-text-merge-clauses");
    fixture
        .execute(
            "CREATE TABLE log (id INT PRIMARY KEY, n INT[], days DATE[], words TEXT[], \
             nums NUMERIC[])",
        )
        .expect("create the target");
    let writes = [
        (
            "INSERT (id, nums) VALUES (id, ARRAY[n, f])",
            "nums",
            "{1.5,0.1}",
        ),
        (
            "INSERT (id, nums) VALUES (src.id, ARRAY[n])",
            "nums",
            "{1.50}",
        ),
        (
            "INSERT (id, nums) VALUES (id, ARRAY[i, n])",
            "nums",
            "{42,1.50}",
        ),
        ("INSERT (id, n) VALUES (id, ARRAY[n])", "n", "{2}"),
        ("INSERT (id, n) VALUES (id, ARRAY[i])", "n", "{42}"),
        (
            "INSERT (id, words) VALUES (id, ARRAY[n, f])",
            "words",
            "{1.5,0.1}",
        ),
        (
            "INSERT (id, days) VALUES (id, ARRAY[d])",
            "days",
            "{2026-01-02}",
        ),
        (
            "INSERT (id, nums) VALUES (id, ARRAY[n, (SELECT v FROM q)])",
            "nums",
            "{1.50,2.5}",
        ),
        ("UPDATE SET nums = ARRAY[src.n, i]", "nums", "{1.50,42}"),
        ("UPDATE SET words = ARRAY[src.n, i]", "words", "{1.50,42}"),
        ("BY SOURCE THEN UPDATE SET nums = log.n", "nums", "{7,8}"),
        ("BY SOURCE THEN UPDATE SET words = log.n", "words", "{7,8}"),
    ];

    // Act
    let found = writes.map(|(action, column, _)| {
        fixture
            .execute("DELETE FROM log")
            .expect("empty the target");
        let (join, clause) = if action.starts_with("INSERT") {
            ("src.id", "WHEN NOT MATCHED THEN")
        } else {
            fixture
                .execute("INSERT INTO log (id, n) VALUES (1, ARRAY[7, 8])")
                .expect("a row to update");
            if action.starts_with("BY SOURCE") {
                ("src.id + 1", "WHEN NOT MATCHED")
            } else {
                ("src.id", "WHEN MATCHED THEN")
            }
        };
        let write = format!(
            "WITH q AS (SELECT 2.5 AS v) MERGE INTO log USING src ON log.id = {join} \
             {clause} {action}"
        );
        let query = format!("SELECT {column}::text FROM log");
        (action, outcome(&fixture, &write, &query))
    });

    // Assert
    let expected = writes.map(|(action, _, stored)| (action, stored.to_owned()));
    assert_eq!(found, expected);
}

#[test]
fn should_store_dates_that_are_appended_to_an_array_of_timestamps() {
    // Arrange
    let fixture = sources("array-text-append");
    let values = [
        (
            "ARRAY[tz] || d",
            "{\"2026-01-02 03:04:05+00\",\"2026-01-02 00:00:00+00\"}",
        ),
        (
            "d || ARRAY[ts]",
            "{\"2026-01-02 00:00:00\",\"2026-01-02 03:04:05\"}",
        ),
        (
            "ARRAY[d] || ARRAY[ts]",
            "{\"2026-01-02 00:00:00\",\"2026-01-02 03:04:05\"}",
        ),
        ("ARRAY[tm] || ttz", "{03:04:05+00,03:04:05+00}"),
        ("ARRAY[n] || i", "{1.50,42}"),
    ];

    // Act
    let found = values.map(|(value, _)| {
        let write = format!("UPDATE doc SET txt = q.v FROM (SELECT {value} AS v FROM src) q");
        (
            value.to_owned(),
            outcome(&fixture, &write, "SELECT txt FROM doc"),
        )
    });

    // Assert
    assert_eq!(found.to_vec(), owned(values));
}

#[test]
fn should_refuse_a_source_array_of_types_that_do_not_match() {
    // Arrange
    let fixture = sources("array-text-mismatch");
    let writes = [
        "MERGE INTO doc USING src ON doc.id = src.id WHEN MATCHED THEN UPDATE SET txt = ARRAY[b, i]",
        "UPDATE doc SET txt = q.v FROM (SELECT ARRAY[b, i] AS v FROM src) q",
        "WITH q AS (UPDATE src SET i = i RETURNING ARRAY[b, i] AS v) \
         UPDATE doc SET txt = v FROM q",
    ];

    // Act
    let errors = writes.map(|sql| fixture.error(sql));
    let kept = fixture.rows("SELECT txt FROM doc");

    // Assert
    for (sql, error) in writes.iter().zip(&errors) {
        assert_eq!(error.sql_state(), "42804", "{sql}: {error}");
    }
    assert_eq!(kept, vec![vec![Value::String("o".to_owned())]]);
}

/// Arrays of `time` and `interval` have a common type, although a `time` and an
/// `interval` have none.
#[test]
fn should_store_an_array_of_times_beside_one_of_intervals() {
    // Arrange
    let fixture = sources("array-text-intervals");
    let cases = [
        (
            "MERGE INTO acc USING src ON acc.id = src.id \
             WHEN MATCHED THEN UPDATE SET waits = ARRAY[ARRAY[tm], ARRAY[iv]]",
            "SELECT waits::text FROM acc",
        ),
        (
            "MERGE INTO acc USING src ON acc.id = src.id \
             WHEN MATCHED THEN UPDATE SET txt = ARRAY[ARRAY[tm], ARRAY[iv]]",
            "SELECT txt FROM acc",
        ),
        (
            "UPDATE acc SET txt = ARRAY[ARRAY[iv], ARRAY[tm]] FROM src WHERE src.id = acc.id",
            "SELECT txt FROM acc",
        ),
    ];

    // Act
    let found = cases.map(|(write, query)| outcome(&fixture, write, query));

    // Assert
    let expected = [
        "{{03:04:05},{\"1 day\"}}",
        "{{03:04:05},{\"1 day\"}}",
        "{{\"1 day\"},{03:04:05}}",
    ];
    assert_eq!(found, expected);
}

#[test]
fn should_type_a_column_of_a_lateral_query_by_the_tables_beside_it() {
    // Arrange
    let fixture = sources("array-text-lateral");
    let cases = [
        (
            "UPDATE doc SET txt = q.v FROM src CROSS JOIN LATERAL (SELECT src.j AS v) q",
            "{\"k\": 1}",
        ),
        (
            "UPDATE doc SET txt = q.v::text FROM src, LATERAL (SELECT ARRAY[src.i] AS v) q",
            "{42}",
        ),
        (
            "UPDATE doc SET txt = q.v FROM src, LATERAL (SELECT ARRAY[src.b] AS v) q, src other",
            "{t}",
        ),
        (
            "UPDATE doc SET txt = q.v FROM src, LATERAL (SELECT src.ts AS v) q",
            "2026-01-02 03:04:05",
        ),
    ];

    // Act
    let found = cases.map(|(write, _)| (write, outcome(&fixture, write, "SELECT txt FROM doc")));

    // Assert
    let expected = cases.map(|(write, stored)| (write, stored.to_owned()));
    assert_eq!(found, expected);
}

#[test]
fn should_return_an_array_of_the_columns_of_a_row_image() {
    // Arrange
    let fixture = sources("array-text-images");
    let writes = [
        "MERGE INTO doc USING src ON doc.id = src.id WHEN MATCHED THEN UPDATE SET txt = 'x' \
         RETURNING WITH (OLD AS p, NEW AS q) ARRAY[p.flag]::text, ARRAY[src.n, src.f]::text, \
         ARRAY[p.txt, q.txt]::text",
        "UPDATE doc SET txt = 'o' FROM src WHERE src.id = doc.id \
         RETURNING WITH (OLD AS p, NEW AS q) ARRAY[p.flag]::text, ARRAY[src.n, src.f]::text, \
         ARRAY[q.txt, p.txt]::text",
    ];

    // Act
    let returned = writes.map(|sql| fixture.rows(sql));

    // Assert
    let expected = ["{t}", "{1.5,0.1}", "{o,x}"].map(|text| Value::String(text.to_owned()));
    assert_eq!(returned, [vec![expected.to_vec()], vec![expected.to_vec()]]);
}
