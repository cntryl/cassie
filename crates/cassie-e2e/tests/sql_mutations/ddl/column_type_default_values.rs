//! `ALTER COLUMN ... TYPE` converts the rows and the default alike (#2114).
//!
//! The expected texts are what `PostgreSQL` 18.6 stores, in the converted row
//! and in a row that takes the default afterwards.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

/// A type, a default, its text in a character column and its text as a `NAME`.
type Scalar = (&'static str, &'static str, &'static str, &'static str);

/// The same for an array, then its text in an array of characters and in an
/// array of names.
type Array = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);

const SCALARS: [Scalar; 31] = [
    ("BOOLEAN", "true", "true", "t"),
    ("SMALLINT", "-7", "-7", "-7"),
    (
        "BIGINT",
        "9007199254740993",
        "9007199254740993",
        "9007199254740993",
    ),
    ("REAL", "'1.5'", "1.5", "1.5"),
    ("DOUBLE PRECISION", "'1e300'", "1e+300", "1e+300"),
    ("NUMERIC(6,2)", "1.50", "1.50", "1.50"),
    (
        "NUMERIC",
        "'12345678901234567890.123'",
        "12345678901234567890.123",
        "12345678901234567890.123",
    ),
    ("TEXT", r#"'a "b"'"#, r#"a "b""#, r#"a "b""#),
    (
        "TEXT",
        "'éééééééééééééééééééééééééééééééééééééééé'",
        "éééééééééééééééééééééééééééééééééééééééé",
        "ééééééééééééééééééééééééééééééé",
    ),
    ("VARCHAR(10)", "'abc'", "abc", "abc"),
    ("CHAR(5)", "'ab'", "ab", "ab"),
    ("NAME", "'nm'", "nm", "nm"),
    ("BYTEA", r"'\x0102'", r"\x0102", r"\x0102"),
    (
        "UUID",
        "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'",
        "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11",
        "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11",
    ),
    ("DATE", "'2026-01-02'", "2026-01-02", "2026-01-02"),
    ("TIME", "'03:04:05'", "03:04:05", "03:04:05"),
    ("TIMETZ", "'03:04:05+02'", "03:04:05+02", "03:04:05+02"),
    (
        "TIMESTAMP",
        "'2026-01-02 03:04:05'",
        "2026-01-02 03:04:05",
        "2026-01-02 03:04:05",
    ),
    (
        "TIMESTAMPTZ",
        "'2026-01-02 03:04:05+00'",
        "2026-01-02 04:04:05+01",
        "2026-01-02 04:04:05+01",
    ),
    (
        "INTERVAL",
        "'1 day 2 hours'",
        "1 day 02:00:00",
        "1 day 02:00:00",
    ),
    ("JSON", r#"'{"a":1}'"#, r#"{"a":1}"#, r#"{"a":1}"#),
    ("JSONB", r#"'{"a":1}'"#, r#"{"a": 1}"#, r#"{"a": 1}"#),
    ("JSONB", r#"'"x"'"#, r#""x""#, r#""x""#),
    ("BIT(3)", "'101'", "101", "101"),
    ("VARBIT", "'10'", "10", "10"),
    ("INET", "'10.0.0.1/8'", "10.0.0.1/8", "10.0.0.1/8"),
    ("CIDR", "'10.0.0.0/8'", "10.0.0.0/8", "10.0.0.0/8"),
    (
        "MACADDR",
        "'08:00:2b:01:02:03'",
        "08:00:2b:01:02:03",
        "08:00:2b:01:02:03",
    ),
    ("OID", "17", "17", "17"),
    ("same_mood", "'ok'", "ok", "ok"),
    ("same_number", "7", "7", "7"),
];

const ARRAYS: [Array; 26] = [
    ("TEXT[]", "'{}'", "{}", "{}", "{}", "{}"),
    (
        "INT[]",
        "'{1,NULL}'",
        "{1,NULL}",
        "{1,NULL}",
        "{1,NULL}",
        "{1,NULL}",
    ),
    (
        "INT[]",
        "'{{1,2},{3,4}}'",
        "{{1,2},{3,4}}",
        "{{1,2},{3,4}}",
        "{{1,2},{3,4}}",
        "{{1,2},{3,4}}",
    ),
    (
        "TEXT[]",
        r#"'{a,"b c",NULL}'"#,
        r#"{a,"b c",NULL}"#,
        r#"{a,"b c",NULL}"#,
        r#"{a,"b c",NULL}"#,
        r#"{a,"b c",NULL}"#,
    ),
    (
        "TEXT[]",
        "'{éééééééééééééééééééééééééééééééééééééééé}'",
        "{éééééééééééééééééééééééééééééééééééééééé}",
        "{ééééééééééééééééééééééééééééééé",
        "{éééééééééééééééééééééééééééééééééééééééé}",
        "{ééééééééééééééééééééééééééééééé}",
    ),
    (
        "BOOLEAN[]",
        "'{true,false,NULL}'",
        "{t,f,NULL}",
        "{t,f,NULL}",
        "{true,false,NULL}",
        "{t,f,NULL}",
    ),
    (
        "BIGINT[]",
        "'{9007199254740993}'",
        "{9007199254740993}",
        "{9007199254740993}",
        "{9007199254740993}",
        "{9007199254740993}",
    ),
    (
        "FLOAT8[]",
        "'{1e300,2.5}'",
        "{1e+300,2.5}",
        "{1e+300,2.5}",
        "{1e+300,2.5}",
        "{1e+300,2.5}",
    ),
    ("REAL[]", "'{1.5}'", "{1.5}", "{1.5}", "{1.5}", "{1.5}"),
    (
        "NUMERIC(6,2)[]",
        "'{1.50}'",
        "{1.50}",
        "{1.50}",
        "{1.50}",
        "{1.50}",
    ),
    ("VARCHAR(5)[]", "'{ab}'", "{ab}", "{ab}", "{ab}", "{ab}"),
    (
        "CHAR(4)[]",
        "'{abcd}'",
        "{abcd}",
        "{abcd}",
        "{abcd}",
        "{abcd}",
    ),
    ("NAME[]", "'{nm}'", "{nm}", "{nm}", "{nm}", "{nm}"),
    (
        "BYTEA[]",
        r#"'{"\\x0102"}'"#,
        r#"{"\\x0102"}"#,
        r#"{"\\x0102"}"#,
        r#"{"\\x0102"}"#,
        r#"{"\\x0102"}"#,
    ),
    (
        "UUID[]",
        "'{a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11}'",
        "{a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11}",
        "{a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11}",
        "{a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11}",
        "{a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11}",
    ),
    (
        "DATE[]",
        "'{2026-01-02}'",
        "{2026-01-02}",
        "{2026-01-02}",
        "{2026-01-02}",
        "{2026-01-02}",
    ),
    (
        "TIME[]",
        "'{03:04:05}'",
        "{03:04:05}",
        "{03:04:05}",
        "{03:04:05}",
        "{03:04:05}",
    ),
    (
        "TIMETZ[]",
        "'{03:04:05+02}'",
        "{03:04:05+02}",
        "{03:04:05+02}",
        "{03:04:05+02}",
        "{03:04:05+02}",
    ),
    (
        "TIMESTAMP[]",
        r#"'{"2026-01-02 03:04:05"}'"#,
        r#"{"2026-01-02 03:04:05"}"#,
        r#"{"2026-01-02 03:04:05"}"#,
        r#"{"2026-01-02 03:04:05"}"#,
        r#"{"2026-01-02 03:04:05"}"#,
    ),
    (
        "TIMESTAMPTZ[]",
        r#"'{"2026-01-02 03:04:05+00"}'"#,
        r#"{"2026-01-02 04:04:05+01"}"#,
        r#"{"2026-01-02 04:04:05+01"}"#,
        r#"{"2026-01-02 04:04:05+01"}"#,
        r#"{"2026-01-02 04:04:05+01"}"#,
    ),
    (
        "INTERVAL[]",
        r#"'{"1 day 2 hours"}'"#,
        r#"{"1 day 02:00:00"}"#,
        r#"{"1 day 02:00:00"}"#,
        r#"{"1 day 02:00:00"}"#,
        r#"{"1 day 02:00:00"}"#,
    ),
    (
        "JSON[]",
        r#"'{"{\"a\":1}"}'"#,
        r#"{"{\"a\":1}"}"#,
        r#"{"{\"a\":1}"}"#,
        r#"{"{\"a\":1}"}"#,
        r#"{"{\"a\":1}"}"#,
    ),
    (
        "JSONB[]",
        r#"'{"{\"a\":1}"}'"#,
        r#"{"{\"a\": 1}"}"#,
        r#"{"{\"a\": 1}"}"#,
        r#"{"{\"a\": 1}"}"#,
        r#"{"{\"a\": 1}"}"#,
    ),
    ("BIT(3)[]", "'{101}'", "{101}", "{101}", "{101}", "{101}"),
    (
        "INET[]",
        "'{10.0.0.1/8}'",
        "{10.0.0.1/8}",
        "{10.0.0.1/8}",
        "{10.0.0.1/8}",
        "{10.0.0.1/8}",
    ),
    ("same_mood[]", "'{ok}'", "{ok}", "{ok}", "{ok}", "{ok}"),
];

fn fixture(label: &str) -> SqlFixture {
    let fixture = sql_fixture(label, &[]);
    fixture
        .cassie
        .startup()
        .expect("bootstrap canonical catalog");
    for sql in [
        "CREATE TYPE same_mood AS ENUM ('sad', 'ok')",
        "CREATE DOMAIN same_number AS INT",
        "SET TIME ZONE 'Europe/Berlin'",
    ] {
        fixture
            .execute(sql)
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    fixture
}

/// Gives a column of the type `declared` with the default `literal` each of the
/// types, without and with `USING`. Returns every value that is not the expected
/// one, for a row from before the change and for one that takes the default
/// after it.
fn differences(
    fixture: &SqlFixture,
    (declared, literal): (&str, &str),
    targets: &[(&str, &str)],
) -> Vec<String> {
    let run = |sql: &str| {
        fixture
            .execute(sql)
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    };
    let changes = targets
        .iter()
        .flat_map(|(target, expected)| [(*target, *expected, false), (*target, *expected, true)])
        .enumerate()
        .map(|(number, change)| (format!("c{number}"), change))
        .collect::<Vec<_>>();
    let columns = changes
        .iter()
        .map(|(column, _)| format!(", {column} {declared} DEFAULT {literal}"))
        .collect::<Vec<_>>()
        .concat();
    run(&format!("CREATE TABLE same (id INT{columns})"));
    run("INSERT INTO same (id) VALUES (1)");
    for (column, (target, _, with_using)) in &changes {
        let using = if *with_using {
            format!(" USING {column}::{target}")
        } else {
            String::new()
        };
        run(&format!(
            "ALTER TABLE same ALTER COLUMN {column} TYPE {target}{using}"
        ));
    }
    run("INSERT INTO same (id) VALUES (2)");
    let mut found = Vec::new();
    for (column, (target, expected, with_using)) in &changes {
        let read = if target.ends_with("[]") {
            format!("{column}::text[]::text")
        } else {
            format!("{column}::text")
        };
        let rows = fixture.rows(&format!("SELECT {read} FROM same ORDER BY id"));
        for (row, origin) in rows.iter().zip(["row", "default"]) {
            if row[0] != Value::String((*expected).to_owned()) {
                found.push(format!(
                    "{declared} {literal} to {target}, USING {with_using}: {origin} {:?}",
                    row[0]
                ));
            }
        }
    }
    run("DROP TABLE same");
    found
}

#[test]
fn should_store_the_default_of_a_changed_column_as_its_converted_rows() {
    // Arrange
    let fixture = fixture("type-default-same-scalar");

    // Act
    let found = SCALARS
        .iter()
        .flat_map(|(declared, literal, text, name)| {
            let targets = [
                ("TEXT", *text),
                ("VARCHAR(80)", *text),
                ("CHAR(80)", *text),
                ("NAME", *name),
            ];
            differences(&fixture, (*declared, *literal), &targets)
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn should_store_the_default_of_a_changed_array_column_as_its_converted_rows() {
    // Arrange
    let fixture = fixture("type-default-same-array");

    // Act
    let found = ARRAYS
        .iter()
        .flat_map(|(declared, literal, text, name, elements, names)| {
            let targets = [
                ("TEXT", *text),
                ("VARCHAR(80)", *text),
                ("CHAR(80)", *text),
                ("NAME", *name),
                ("TEXT[]", *elements),
                ("VARCHAR(80)[]", *elements),
                ("CHAR(80)[]", *elements),
                ("NAME[]", *names),
            ];
            differences(&fixture, (*declared, *literal), &targets)
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn should_cast_an_array_to_a_name_or_a_length_by_its_text() {
    // Arrange
    let fixture = fixture("type-default-same-cast");
    let cases = [
        ("ARRAY[1,NULL]::char(8)", "{1,NULL}"),
        ("CAST(ARRAY[true,false] AS char(3))", "{t,"),
        ("ARRAY['a b']::bpchar", r#"{"a b"}"#),
        ("ARRAY[true,NULL]::name[]::text", "{t,NULL}"),
        ("ARRAY[1e300::float8]::name[]::text", "{1e+300}"),
        (
            "CAST(ARRAY[repeat('é', 40)] AS name[])::text",
            "{ééééééééééééééééééééééééééééééé}",
        ),
        ("'{{a,b}}'::name[]::text", "{{a,b}}"),
    ];

    for (expression, expected) in cases {
        // Act
        let rows = fixture.rows(&format!("SELECT {expression}"));

        // Assert
        assert_eq!(
            rows,
            vec![vec![Value::String(expected.to_owned())]],
            "{expression}"
        );
    }
}
