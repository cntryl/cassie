//! An array that is assigned to a column of another type: each element is
//! converted as a single value of its type is (#2431, `PostgreSQL` 18.6).

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn arrays(label: &str) -> SqlFixture {
    let fixture = sql_fixture(
        label,
        &[
            "CREATE TYPE mood AS ENUM ('sad', 'so so')",
            "CREATE TABLE src (id INT PRIMARY KEY, i INT, f DOUBLE PRECISION, b BOOLEAN, \
             ch CHAR(5), e mood, tm TIME, ints INT[], floats FLOAT8[], nums NUMERIC[], \
             texts TEXT[], chars CHAR(5)[], moments TIMESTAMP(3)[], bigs BIGINT[])",
            "INSERT INTO src VALUES (1, 42, 0.1, TRUE, 'ab', 'so so', '23:59:59.5', \
             '{1,NULL,3}', '{1.5,2.5,-0.5}', '{1.50,2}', '{7,8}', '{ab,c}', \
             '{2026-01-02 03:04:05.678}', '{5000000000}')",
            "CREATE TABLE dst (id INT PRIMARY KEY, words TEXT[], whole INT[], exact NUMERIC[], \
             short VARCHAR(4)[], docs JSONB[], txt TEXT, extra INT)",
            "INSERT INTO dst (id) VALUES (1)",
        ],
    );
    fixture
        .execute("SET timezone = 'UTC'")
        .expect("set the time zone");
    fixture
}

/// The text of `column` in the last row of `dst`, or the state of the error of
/// `write`.
fn stored(fixture: &SqlFixture, write: &str, column: &str) -> String {
    if let Err(error) = fixture.execute(write) {
        return format!("error {}", error.sql_state());
    }
    let query = format!("SELECT {column}::text FROM dst ORDER BY id DESC LIMIT 1");
    match &fixture.rows(&query)[0][0] {
        Value::String(text) => text.clone(),
        other => format!("{other:?}"),
    }
}

#[test]
fn should_convert_the_elements_of_an_array_for_its_column() {
    // Arrange
    let fixture = arrays("array-column-elements");
    let assignments = [
        ("words", "ARRAY[i]", "{42}"),
        ("words", "ARRAY[src.i, 7]", "{42,7}"),
        ("words", "ARRAY[b]", "{true}"),
        ("words", "ARRAY[e]", "{\"so so\"}"),
        ("words", "ARRAY[ch]", "{ab}"),
        ("words", "ARRAY[tm]", "{23:59:59.5}"),
        ("words", "ints", "{1,NULL,3}"),
        ("words", "chars", "{ab,c}"),
        ("words", "moments", "{\"2026-01-02 03:04:05.678\"}"),
        ("words", "ARRAY[ints, ints]", "{{1,NULL,3},{1,NULL,3}}"),
        ("words", "'{}'::int[]", "{}"),
        ("words", "ARRAY[NULL::int]", "{NULL}"),
        ("words", "ARRAY(SELECT z.i FROM src z)", "{42}"),
        ("exact", "ARRAY[i, f]", "{42,0.1}"),
        ("exact", "ints", "{1,NULL,3}"),
        ("whole", "floats", "{2,2,0}"),
        ("whole", "nums", "{2,2}"),
        ("short", "ints", "{1,NULL,3}"),
        ("txt", "moments", "{\"2026-01-02 03:04:05.678\"}"),
    ];

    // Act
    let found = assignments.map(|(column, value, _)| {
        let write = format!("UPDATE dst SET {column} = {value} FROM src WHERE src.id = dst.id");
        (column, value, stored(&fixture, &write, column))
    });

    // Assert
    let expected = assignments.map(|(column, value, text)| (column, value, text.to_owned()));
    assert_eq!(found, expected);
}

#[test]
fn should_convert_an_array_the_same_on_each_path() {
    // Arrange
    let fixture = arrays("array-column-paths");
    let paths = [
        "MERGE INTO dst USING src ON dst.id = src.id WHEN MATCHED THEN UPDATE SET {c} = {v}",
        "MERGE INTO dst USING src ON dst.id = src.id + 5 \
         WHEN NOT MATCHED THEN INSERT (id, {c}) VALUES (src.id + 1, {v})",
        "UPDATE dst SET {c} = q.v FROM (SELECT id, {v} AS v FROM src) q WHERE q.id = dst.id",
        "UPDATE dst SET ({c}, extra) = (SELECT {v}, 1 FROM src WHERE src.id = dst.id)",
        "UPDATE dst SET ({c}, extra) = (SELECT {v} AS v, 1 FROM src ORDER BY v LIMIT 1)",
        "INSERT INTO dst (id, {c}) SELECT id + 1, {v} FROM src",
        "INSERT INTO dst (id, {c}) SELECT id + 1, {v} FROM src UNION SELECT 0, NULL",
        "INSERT INTO dst (id, {c}) VALUES (2, (SELECT {v} FROM src))",
        "INSERT INTO dst (id, {c}) SELECT id, {v} FROM src \
         ON CONFLICT (id) DO UPDATE SET {c} = excluded.{c}",
        "INSERT INTO dst (id) VALUES (1) ON CONFLICT (id) \
         DO UPDATE SET ({c}, extra) = (SELECT {v}, 1 FROM src)",
        "WITH q AS (SELECT id, {v} AS v FROM src) INSERT INTO dst (id, {c}) SELECT id + 1, v FROM q",
        "WITH q AS (UPDATE src SET f = 1 RETURNING id, {v} AS v) \
         INSERT INTO dst (id, {c}) SELECT id + 1, v FROM q",
    ];
    let assignments = [
        ("words", "ints", "{1,NULL,3}"),
        ("words", "ARRAY[ch]", "{ab}"),
        ("whole", "floats", "{2,2,0}"),
        ("exact", "ARRAY[i, 1.5::float8]", "{42,1.5}"),
        ("txt", "moments", "{\"2026-01-02 03:04:05.678\"}"),
    ];

    // Act
    let found = paths.map(|path| {
        assignments.map(|(column, value, _)| {
            for reset in ["DELETE FROM dst", "INSERT INTO dst (id) VALUES (1)"] {
                fixture.execute(reset).expect("reset the target");
            }
            let write = path.replace("{c}", column).replace("{v}", value);
            (path, value, stored(&fixture, &write, column))
        })
    });

    // Assert
    let expected =
        paths.map(|path| assignments.map(|(_, value, text)| (path, value, text.to_owned())));
    assert_eq!(found, expected);
}

#[test]
fn should_choose_the_rows_of_an_insert_before_their_arrays_are_converted() {
    // Arrange
    let fixture = sql_fixture(
        "array-column-order",
        &[
            "CREATE TABLE many (ints INT[], floats FLOAT8[])",
            "INSERT INTO many VALUES ('{100}', '{1.1}'), ('{9}', '{1.4}'), ('{10}', '{1.4}')",
            "CREATE TABLE sorted (words TEXT[])",
            "CREATE TABLE named (words TEXT[])",
            "CREATE TABLE distinct_rows (whole INT[])",
            "CREATE TABLE one (id INT PRIMARY KEY, words TEXT[], extra INT)",
            "INSERT INTO one VALUES (1, NULL, 0)",
        ],
    );

    // Act
    for write in [
        "INSERT INTO sorted SELECT ints FROM many ORDER BY 1 LIMIT 2",
        "INSERT INTO named SELECT ints AS v FROM many ORDER BY v DESC LIMIT 1",
        "INSERT INTO distinct_rows SELECT DISTINCT floats FROM many",
        "UPDATE one SET (words, extra) = (SELECT ints, 1 FROM many ORDER BY ints LIMIT 1)",
    ] {
        fixture.execute(write).expect("a valid write");
    }

    // Assert
    let texts = |query: &str| {
        fixture
            .rows(query)
            .into_iter()
            .map(|row| format!("{:?}", row[0]))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        texts("SELECT words::text FROM sorted ORDER BY 1"),
        ["String(\"{10}\")", "String(\"{9}\")"]
    );
    assert_eq!(
        texts("SELECT words::text FROM named"),
        ["String(\"{100}\")"]
    );
    assert_eq!(
        texts("SELECT whole::text FROM distinct_rows"),
        ["String(\"{1}\")", "String(\"{1}\")"]
    );
    assert_eq!(texts("SELECT words::text FROM one"), ["String(\"{9}\")"]);
}

#[test]
fn should_refuse_an_array_whose_elements_do_not_fit_the_column() {
    // Arrange
    let fixture = arrays("array-column-refused");
    let refused = [
        ("whole", "texts", "error 42804"),
        ("exact", "texts", "error 42804"),
        ("docs", "ARRAY[e]", "error 42804"),
        ("docs", "ARRAY[tm]", "error 42804"),
        ("docs", "moments", "error 42804"),
        ("whole", "bigs", "error 22003"),
        ("short", "bigs", "error 22001"),
    ];
    let paths = [
        "UPDATE dst SET {c} = {v} FROM src WHERE src.id = dst.id",
        "MERGE INTO dst USING src ON dst.id = src.id WHEN MATCHED THEN UPDATE SET {c} = {v}",
        "UPDATE dst SET ({c}, extra) = (SELECT {v}, 1 FROM src WHERE src.id = dst.id)",
        "INSERT INTO dst (id, {c}) SELECT id + 1, {v} FROM src",
    ];

    // Act
    let found = paths.map(|path| {
        refused.map(|(column, value, _)| {
            let write = path.replace("{c}", column).replace("{v}", value);
            (path, value, stored(&fixture, &write, column))
        })
    });

    // Assert
    let expected =
        paths.map(|path| refused.map(|(_, value, state)| (path, value, state.to_owned())));
    assert_eq!(found, expected);
    assert_eq!(fixture.rows("SELECT id FROM dst").len(), 1);
}
