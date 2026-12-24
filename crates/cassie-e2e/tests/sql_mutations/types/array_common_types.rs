//! The type that the elements of `ARRAY[...]` have in common (#2448,
//! `PostgreSQL` 18.6): it has a length or precision only when each element has it.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn lengths(label: &str) -> SqlFixture {
    let fixture = sql_fixture(
        label,
        &[
            "CREATE DOMAIN short AS VARCHAR(3)",
            "CREATE DOMAIN price AS NUMERIC(6,2)",
            "CREATE TABLE s (id INT PRIMARY KEY, code VARCHAR(3), p NUMERIC(6,2), ch CHAR(4), \
             ch2 CHAR(2), t TEXT, tm0 TIME(0), tm TIME, ts3 TIMESTAMP(3), ts TIMESTAMP, \
             tz0 TIMESTAMPTZ(0), tz TIMESTAMPTZ, bits BIT(3), vb VARBIT(9), dv short, dn price)",
            "INSERT INTO s VALUES (1, 'abc', 12.34, 'ab', 'x', 'long text', '03:04:05', \
             '03:04:05.123456', '2026-01-02 03:04:05.123', '2026-01-02 03:04:05.123456', \
             '2026-01-02 03:04:05+00', '2026-01-02 03:04:05.123456+00', B'101', B'10110', \
             'xyz', 3.21)",
            "CREATE TABLE w (id INT PRIMARY KEY, c TEXT)",
            "INSERT INTO w VALUES (1, 'o')",
        ],
    );
    fixture
        .execute("SET timezone = 'UTC'")
        .expect("set the time zone");
    fixture
}

/// The first value of the first row of `query` as text.
fn text(fixture: &SqlFixture, query: &str) -> String {
    match &fixture.rows(query)[0][0] {
        Value::String(text) => text.clone(),
        other => format!("{other:?}"),
    }
}

#[test]
fn should_keep_a_literal_whole_beside_a_column_with_a_length() {
    // Arrange
    let fixture = lengths("array-literal-length");
    let arrays = [
        ("ARRAY[code, 'long text']", "{abc,\"long text\"}"),
        ("ARRAY['long text', code]", "{\"long text\",abc}"),
        ("ARRAY[p, '1.23456']", "{12.34,1.23456}"),
        ("ARRAY['xyz123', ch]", "{xyz123,\"ab  \"}"),
        ("ARRAY[ch, 'x']", "{\"ab  \",x}"),
        ("ARRAY[tm0, '01:02:03.456']", "{03:04:05,01:02:03.456}"),
        (
            "ARRAY[ts3, '2026-01-02 03:04:05.654321']",
            "{\"2026-01-02 03:04:05.123\",\"2026-01-02 03:04:05.654321\"}",
        ),
        (
            "ARRAY[tz0, '2026-01-02 03:04:05.654321+00']",
            "{\"2026-01-02 03:04:05+00\",\"2026-01-02 03:04:05.654321+00\"}",
        ),
        ("ARRAY[bits, '10110']", "{101,10110}"),
        ("ARRAY[dv, 'long text']", "{xyz,\"long text\"}"),
        ("ARRAY[dn, '1.23456']", "{3.21,1.23456}"),
        ("ARRAY[code, NULL]", "{abc,NULL}"),
    ];

    // Act
    let found = arrays.map(|(array, _)| {
        let selected = text(&fixture, &format!("SELECT {array}::text FROM s"));
        let writes = [
            format!("INSERT INTO w SELECT 1, {array} FROM s"),
            format!("MERGE INTO w USING s ON s.id = w.id WHEN MATCHED THEN UPDATE SET c = {array}"),
        ];
        let stored = writes.map(|write| {
            if write.starts_with("INSERT") {
                fixture.execute("DELETE FROM w").expect("empty the target");
            }
            fixture.execute(&write).expect("store the array");
            text(&fixture, "SELECT c FROM w")
        });
        (array, selected, stored)
    });

    // Assert
    let expected =
        arrays.map(|(array, text)| (array, text.to_owned(), [text.to_owned(), text.to_owned()]));
    assert_eq!(found, expected);
}

#[test]
fn should_find_a_whole_literal_in_an_array() {
    // Arrange
    let fixture = lengths("array-literal-search");

    // Act
    let selected = text(
        &fixture,
        "SELECT count(*)::text FROM s WHERE t = ANY(ARRAY[code, 'long text'])",
    );
    for write in [
        "DELETE FROM s WHERE t <> ALL(ARRAY[code, 'long text'])",
        "DELETE FROM w USING s WHERE s.id = w.id AND s.t <> ALL(ARRAY[s.code, 'long text'])",
        "MERGE INTO w USING s ON s.id = w.id \
         WHEN MATCHED AND s.t = ANY(ARRAY[s.code, 'long text']) THEN UPDATE SET c = 'keep' \
         WHEN MATCHED THEN DELETE",
    ] {
        fixture.execute(write).expect("a valid write");
    }

    // Assert
    assert_eq!(selected, "1");
    assert_eq!(text(&fixture, "SELECT count(*)::text FROM s"), "1");
    assert_eq!(text(&fixture, "SELECT c FROM w"), "keep");
}

#[test]
fn should_give_two_lengths_of_one_type_a_common_type() {
    // Arrange
    let fixture = lengths("array-two-lengths");
    let pairs = [
        (
            "ts",
            "ts3, ts",
            "{\"2026-01-02 03:04:05.123\",\"2026-01-02 03:04:05.123456\"}",
        ),
        ("tm", "tm0, tm", "{03:04:05,03:04:05.123456}"),
        (
            "tz",
            "tz, tz0",
            "{\"2026-01-02 03:04:05.123456+00\",\"2026-01-02 03:04:05+00\"}",
        ),
        ("vb", "bits, vb", "{101,10110}"),
        ("p", "p, 1.23456", "{12.34,1.23456}"),
        ("t", "code, t", "{abc,\"long text\"}"),
        ("ch", "ch, ch2", "{\"ab  \",\"x \"}"),
    ];

    // Act
    let found = pairs.map(|(value, elements, _)| {
        let query = format!(
            "SELECT ARRAY[{elements}]::text || ({value} = ANY(ARRAY[{elements}]))::text FROM s"
        );
        let write = format!(
            "MERGE INTO w USING s ON s.id = w.id AND s.{value} = ANY(ARRAY[{elements}]) \
             WHEN MATCHED THEN UPDATE SET c = '{value}'"
        );
        fixture.execute(&write).expect("a valid write");
        let stored = text(&fixture, "SELECT c FROM w");
        (stored, text(&fixture, &query))
    });

    // Assert
    let expected = pairs.map(|(value, _, array)| (value.to_owned(), format!("{array}true")));
    assert_eq!(found, expected);
}

#[test]
fn should_compare_the_char_elements_of_an_array_without_their_blanks() {
    // Arrange
    let fixture = lengths("array-char-elements");
    let conditions = [
        ("ch = ANY(ARRAY[ch])", "true"),
        ("ch <> ALL(ARRAY[ch, 'x'])", "false"),
        ("'ab' = ANY(ARRAY[ch, 'x'])", "true"),
        ("'ab   ' = ANY(ARRAY[ch])", "true"),
        ("t = ANY(ARRAY[ch])", "false"),
        ("ARRAY[ch, ch2] @> ARRAY[ch]", "true"),
        ("ARRAY[ch] && ARRAY[ch, ch2]", "true"),
        ("ARRAY[ch2] = ARRAY[ch]", "false"),
        ("array_position(ARRAY[ch, 'x'], 'x')", "2"),
        ("array_position(ARRAY[ch2, ch2], ch2)", "1"),
    ];

    // Act
    let found = conditions.map(|(condition, _)| {
        let query = format!("SELECT ({condition})::text FROM s");
        (condition, text(&fixture, &query))
    });
    fixture
        .execute(
            "MERGE INTO w USING s ON s.id = w.id AND s.ch = ANY(ARRAY[s.ch, 'x']) \
             WHEN MATCHED THEN UPDATE SET c = 'm' \
             WHEN NOT MATCHED THEN INSERT (id, c) VALUES (s.id + 100, 'second')",
        )
        .expect("merge by a char value");

    // Assert
    let expected = conditions.map(|(condition, value)| (condition, value.to_owned()));
    assert_eq!(found, expected);
    assert_eq!(text(&fixture, "SELECT string_agg(c, ',') FROM w"), "m");
}

#[test]
fn should_give_bit_strings_or_networks_a_common_type() {
    // Arrange
    let fixture = sql_fixture(
        "array-extended-types",
        &[
            "CREATE TABLE s (bits BIT(3), vb VARBIT, ip INET, cd CIDR)",
            "INSERT INTO s VALUES (B'101', B'1011', '10.0.0.1', '10.0.0.0/8')",
        ],
    );
    let arrays = [
        ("bits, vb", "bit[]", "{101,1011}"),
        ("vb, bits", "bit varying[]", "{1011,101}"),
        ("ip, cd", "inet[]", "{10.0.0.1,10.0.0.0/8}"),
        ("cd, ip", "inet[]", "{10.0.0.0/8,10.0.0.1}"),
    ];

    // Act
    let found = arrays.map(|(elements, _, _)| {
        let first = elements.split(',').next().unwrap_or(elements);
        let queries = [
            format!("SELECT pg_typeof(ARRAY[{elements}])::text FROM s"),
            format!("SELECT ARRAY[{elements}]::text FROM s"),
            format!("SELECT ({first} = ANY(ARRAY[{elements}]))::text FROM s"),
        ];
        (elements, queries.map(|query| text(&fixture, &query)))
    });
    let refused = fixture.error("SELECT ARRAY[bits, ip] FROM s");

    // Assert
    let expected = arrays
        .map(|(elements, kind, array)| (elements, [kind, array, "true"].map(ToOwned::to_owned)));
    assert_eq!(found, expected);
    assert_eq!(refused.sql_state(), "42804", "{refused}");
}
