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

static SCALARS: [Scalar; 31] = [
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

static ARRAYS: [Array; 29] = [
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
    (
        "TIMESTAMP[]",
        "'{infinity,-infinity}'",
        "{infinity,-infinity}",
        "{infinity,-infinity}",
        "{infinity,-infinity}",
        "{infinity,-infinity}",
    ),
    (
        "TIMESTAMP[]",
        r#"'{"0044-03-15 12:00:00 BC","20000-01-01 00:00:00.5"}'"#,
        r#"{"0044-03-15 12:00:00 BC","20000-01-01 00:00:00.5"}"#,
        r#"{"0044-03-15 12:00:00 BC","20000-01-01 00:00:00.5"}"#,
        r#"{"0044-03-15 12:00:00 BC","20000-01-01 00:00:00.5"}"#,
        r#"{"0044-03-15 12:00:00 BC","20000-01-01 00:00:00.5"}"#,
    ),
    (
        "TIME[]",
        "'{24:00:00}'",
        "{24:00:00}",
        "{24:00:00}",
        "{24:00:00}",
        "{24:00:00}",
    ),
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

/// Names that a statement has to write in quotes, without them.
static QUOTED: [&str; 4] = ["Num", "a.b", "my col", r#"q""t"#];

fn run(fixture: &SqlFixture, sql: &str) {
    fixture
        .execute(sql)
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// The types that a scalar is changed to, with the text it has in each.
fn scalar_targets((_, _, text, name): Scalar) -> Vec<(&'static str, &'static str)> {
    vec![
        ("TEXT", text),
        ("VARCHAR(80)", text),
        ("CHAR(80)", text),
        ("NAME", name),
    ]
}

/// The types that an array is changed to, with the text it has in each.
fn array_targets((_, _, text, name, elements, names): Array) -> Vec<(&'static str, &'static str)> {
    vec![
        ("TEXT", text),
        ("VARCHAR(80)", text),
        ("CHAR(80)", text),
        ("NAME", name),
        ("TEXT[]", elements),
        ("VARCHAR(80)[]", elements),
        ("CHAR(80)[]", elements),
        ("NAME[]", names),
    ]
}

/// Gives a column of the type `declared` with the value `literal` each of the
/// types, without and with `USING`. Returns every value that is not the expected
/// one, for a row from before the change and for one from after it that takes the
/// default: `literal` if the column `has_default`, else NULL. The names of the
/// columns begin with `name`.
fn differences(
    fixture: &SqlFixture,
    name: &str,
    has_default: bool,
    (declared, literal): (&str, &str),
    targets: &[(&str, &str)],
) -> Vec<String> {
    let changes = targets
        .iter()
        .flat_map(|(target, expected)| [(*target, *expected, false), (*target, *expected, true)])
        .enumerate()
        .map(|(number, change)| (format!("\"{name}{number}\""), change))
        .collect::<Vec<_>>();
    let default = if has_default {
        format!(" DEFAULT {literal}")
    } else {
        String::new()
    };
    let columns = changes
        .iter()
        .map(|(column, _)| format!(", {column} {declared}{default}"))
        .collect::<Vec<_>>()
        .concat();
    run(fixture, &format!("CREATE TABLE same (id INT{columns})"));
    let values = format!(", {literal}").repeat(changes.len());
    run(fixture, &format!("INSERT INTO same VALUES (1{values})"));
    let mut found = Vec::new();
    let mut altered_columns = Vec::new();
    for (column, (target, expected, with_using)) in changes {
        let using = if with_using {
            format!(" USING {column}::{target}")
        } else {
            String::new()
        };
        let change = format!("{column} {declared}{default} TYPE {target}{using}");
        let altered = fixture.execute(&format!(
            "ALTER TABLE same ALTER COLUMN {column} TYPE {target}{using}"
        ));
        match altered {
            Ok(_) => altered_columns.push((column, target, expected, change)),
            Err(error) => found.push(format!("{change}: {error}")),
        }
    }
    run(fixture, "INSERT INTO same (id) VALUES (2)");
    for (column, target, expected, change) in altered_columns {
        let read = if target.ends_with("[]") {
            format!("{column}::text[]::text")
        } else {
            format!("{column}::text")
        };
        let expected = Value::String(expected.to_owned());
        let default = if has_default {
            expected.clone()
        } else {
            Value::Null
        };
        let rows = fixture.rows(&format!("SELECT {read} FROM same ORDER BY id"));
        if rows != [[expected], [default]] {
            found.push(format!("{change}: {rows:?}"));
        }
    }
    run(fixture, "DROP TABLE same");
    found
}

#[test]
fn should_store_the_default_of_a_changed_column_as_its_converted_rows() {
    // Arrange
    let fixture = fixture("type-default-same-scalar");

    // Act
    let found = SCALARS
        .iter()
        .flat_map(|source| {
            let value = (source.0, source.1);
            differences(&fixture, "c", true, value, &scalar_targets(*source))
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
        .flat_map(|source| {
            let value = (source.0, source.1);
            differences(&fixture, "c", true, value, &array_targets(*source))
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn should_convert_a_column_whose_name_needs_quotes() {
    // Arrange
    let fixture = fixture("type-default-quoted-scalar");

    // Act
    let found = QUOTED
        .iter()
        .flat_map(|name| SCALARS.iter().map(move |source| (*name, *source)))
        .flat_map(|(name, source)| {
            let value = (source.0, source.1);
            differences(&fixture, name, true, value, &scalar_targets(source))
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn should_convert_an_array_column_whose_name_needs_quotes() {
    // Arrange
    let fixture = fixture("type-default-quoted-array");

    // Act
    let found = QUOTED
        .iter()
        .flat_map(|name| ARRAYS.iter().map(move |source| (*name, *source)))
        .flat_map(|(name, source)| {
            let value = (source.0, source.1);
            differences(&fixture, name, true, value, &array_targets(source))
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn should_convert_a_column_without_a_default() {
    // Arrange
    let fixture = fixture("type-default-none");
    let sources = SCALARS
        .iter()
        .map(|source| ((source.0, source.1), scalar_targets(*source)))
        .chain(
            ARRAYS
                .iter()
                .map(|source| ((source.0, source.1), array_targets(*source))),
        );

    // Act
    let mut found = Vec::new();
    for (value, targets) in sources {
        for name in ["c"].iter().chain(&QUOTED) {
            found.extend(differences(&fixture, name, false, value, &targets));
        }
    }

    // Assert
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn should_change_only_the_named_one_of_columns_that_differ_in_case() {
    for [float, booleans] in [
        ["", ""],
        [r#" USING "Num"::text"#, r#" USING "NUM"::name[]"#],
    ] {
        // Arrange
        let fixture = fixture("type-default-case-twins");
        for sql in [
            "CREATE TABLE twins (id INT, num TIMESTAMPTZ DEFAULT '2026-01-02 03:04:05+00', \
             \"Num\" FLOAT8 DEFAULT '1e300', \"NUM\" BOOLEAN[] DEFAULT '{true}')",
            "INSERT INTO twins (id) VALUES (1)",
        ] {
            run(&fixture, sql);
        }

        // Act
        for sql in [
            format!("ALTER TABLE twins ALTER COLUMN \"Num\" TYPE TEXT{float}"),
            format!("ALTER TABLE twins ALTER COLUMN \"NUM\" TYPE NAME[]{booleans}"),
            "INSERT INTO twins (id) VALUES (2)".to_owned(),
        ] {
            run(&fixture, &sql);
        }

        // Assert
        let expected = [
            "2026-01-02 04:04:05+01",
            "timestamp with time zone",
            "1e+300",
            "text",
            "{t}",
            "name[]",
        ];
        assert_eq!(
            fixture.rows(
                "SELECT num::text, pg_typeof(num)::text, \"Num\"::text, pg_typeof(\"Num\")::text, \
                 \"NUM\"::text, pg_typeof(\"NUM\")::text FROM twins ORDER BY id"
            ),
            vec![expected.map(|text| Value::String(text.to_owned())).to_vec(); 2],
            "{float}"
        );
    }
}

#[test]
fn should_convert_a_column_of_a_table_whose_name_needs_quotes() {
    for table in [r#""T1""#, r#""t.x""#, r#""t""z""#] {
        for with_using in [false, true] {
            // Arrange
            let fixture = fixture("type-default-quoted-table");
            for sql in [
                format!(
                    "CREATE TABLE {table} (id INT, \"Num\" FLOAT8 DEFAULT '1e300', \
                     flag BOOLEAN DEFAULT true)"
                ),
                format!("INSERT INTO {table} (id) VALUES (1)"),
            ] {
                run(&fixture, &sql);
            }
            let using = |expression: &str| {
                if with_using {
                    format!(" USING {table}.{expression}")
                } else {
                    String::new()
                }
            };

            // Act
            for sql in [
                format!(
                    "ALTER TABLE {table} ALTER COLUMN \"Num\" TYPE TEXT{}",
                    using("\"Num\"::text")
                ),
                format!(
                    "ALTER TABLE {table} ALTER COLUMN flag TYPE NAME{}",
                    using("flag::name")
                ),
                format!("INSERT INTO {table} (id) VALUES (2)"),
            ] {
                run(&fixture, &sql);
            }

            // Assert
            assert_eq!(
                fixture.rows(&format!(
                    "SELECT \"Num\"::text, flag::text FROM {table} ORDER BY id"
                )),
                vec![
                    ["1e+300", "t"]
                        .map(|text| Value::String(text.to_owned()))
                        .to_vec();
                    2
                ],
                "{table}, USING {with_using}"
            );
        }
    }
}

#[test]
fn should_convert_a_column_that_is_named_with_its_table_or_schema() {
    for table in ["plain", r#""T1""#, r#""t.x""#, r#""t""z""#] {
        for altered in [table.to_owned(), format!("public.{table}")] {
            // Arrange
            let fixture = fixture("type-default-qualified");
            for sql in [
                format!("CREATE TABLE {table} (id INT, a FLOAT8, b FLOAT8, c FLOAT8)"),
                format!("INSERT INTO {table} VALUES (1, '1e300', '1e300', '1e300')"),
            ] {
                run(&fixture, &sql);
            }

            // Act
            for (column, qualifier) in [
                ("a", String::new()),
                ("b", format!("{table}.")),
                ("c", format!("public.{table}.")),
            ] {
                run(
                    &fixture,
                    &format!(
                        "ALTER TABLE {altered} ALTER COLUMN {column} TYPE TEXT \
                         USING {qualifier}{column}::text"
                    ),
                );
            }

            // Assert
            assert_eq!(
                fixture.rows(&format!("SELECT a, b, c FROM {table}")),
                vec![vec![Value::String("1e+300".to_owned()); 3]],
                "ALTER TABLE {altered}"
            );
        }
    }
}

#[test]
fn should_refuse_a_type_without_an_assignment_cast_for_a_name_in_quotes() {
    // Arrange
    let fixture = fixture("type-default-quoted-refused");

    for name in QUOTED {
        run(
            &fixture,
            &format!("CREATE TABLE refused (id INT, \"{name}\" TEXT)"),
        );
        run(&fixture, "INSERT INTO refused VALUES (1, '5')");
        for using in [String::new(), format!(" USING \"{name}\"")] {
            // Act
            let error = fixture.error(&format!(
                "ALTER TABLE refused ALTER COLUMN \"{name}\" TYPE INT{using}"
            ));

            // Assert
            assert_eq!(error.sql_state(), "42804", "{name}{using}: {error}");
        }
        run(&fixture, "DROP TABLE refused");
    }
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
