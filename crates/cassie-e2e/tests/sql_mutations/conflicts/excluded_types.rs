//! `EXCLUDED.c` has the declared type of the column, as the stored row has
//! (#2424). The expected values are those of PostgreSQL 18.6.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

fn started(label: &str, setup: &[&str]) -> SqlFixture {
    let mut fixture = sql_fixture(label, &[]);
    fixture.cassie.startup().expect("start Cassie");
    fixture.session = fixture.cassie.create_session("tester", None);
    for sql in setup {
        run(&fixture, sql);
    }
    fixture
}

fn run(fixture: &SqlFixture, sql: &str) {
    fixture
        .execute(sql)
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// The only value that `sql` returns, or the error, as text.
fn text(fixture: &SqlFixture, sql: &str) -> String {
    match fixture.execute(sql) {
        Ok(result) => match result.rows() {
            [row] => match row.as_slice() {
                [Value::String(text)] => text.clone(),
                other => format!("{other:?}"),
            },
            rows => format!("{} rows", rows.len()),
        },
        Err(error) => format!("{}: {error}", error.sql_state()),
    }
}

/// The texts of `expressions`, `~` for NULL, with `|` between them.
fn joined(expressions: &[&str]) -> String {
    let texts = expressions
        .iter()
        .map(|expression| format!("coalesce(({expression})::text, '~')"))
        .collect::<Vec<_>>();
    format!("concat_ws('|', {})", texts.join(", "))
}

/// A type, a value, expressions over the column `{c}` and what they give.
type Case = (
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static str,
);

const TYPES: [Case; 36] = [
    (
        "NUMERIC",
        "2.5",
        &[
            "{c} * 2",
            "t.c + {c} * 2",
            "round({c})",
            "{c}::int",
            "-{c}",
            "{c} % 2",
            "{c} > 1",
            "{c} BETWEEN 1 AND 3",
            "to_jsonb({c})",
            "{c}",
        ],
        "5.0|7.5|3|3|-2.5|0.5|true|true|2.5|2.5",
    ),
    (
        "NUMERIC",
        "12345678901234567890.123456789",
        &["{c} + 1", "{c} / 3"],
        "12345678901234567891.123456789|4115226300411522630.041152263",
    ),
    ("NUMERIC", "'NaN'", &["{c} + 1", "{c} > 1"], "NaN|true"),
    ("NUMERIC", "'1e3'", &["{c}", "{c} * 2"], "1000|2000"),
    (
        "NUMERIC",
        "NULL",
        &["{c} IS NULL", "{c} * 2", "coalesce({c}, 1.5) * 2"],
        "true|~|3.0",
    ),
    (
        "NUMERIC(10,2)",
        "2.5",
        &["{c}", "{c} * 2", "{c} * {c}", "to_json({c})"],
        "2.50|5.00|6.2500|2.50",
    ),
    (
        "NUMERIC(5,0)",
        "41.5",
        &["{c}", "{c} / 4"],
        "42|10.5000000000000000",
    ),
    (
        "REAL",
        "'16777217'",
        &["{c}", "{c} * 2", "{c}::numeric", "{c} > 1", "to_jsonb({c})"],
        "1.6777216e+07|33554432|16777200|true|16777216",
    ),
    (
        "REAL",
        "0.1",
        &["{c}", "-{c}", "{c}::float8", "abs({c})"],
        "0.1|-0.1|0.10000000149011612|0.1",
    ),
    (
        "FLOAT8",
        "0.1",
        &["{c}", "{c} * 3", "{c}::numeric"],
        "0.1|0.30000000000000004|0.1",
    ),
    (
        "BIGINT",
        "9007199254740993",
        &["{c}", "{c} + 1", "{c} * 2.5"],
        "9007199254740993|9007199254740994|22517998136852482.5",
    ),
    ("SMALLINT", "7", &["{c} * 2", "{c} / 2"], "14|3"),
    (
        "BOOLEAN",
        "true",
        &["NOT {c}", "{c} AND false"],
        "false|false",
    ),
    ("CHAR(5)", "'ab'", &["length({c})", "{c} || 'z'"], "2|abz"),
    (
        "VARCHAR(5)",
        "'a b '",
        &["length({c})", "upper({c})", "{c} || 'z'"],
        "4|A B |a b z",
    ),
    (
        "UUID",
        "'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11'",
        &["{c}", "{c} = 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'"],
        "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11|true",
    ),
    (
        "INET",
        "'10.0.0.1/24'",
        &["{c}", "host({c})", "masklen({c})", "network({c})"],
        "10.0.0.1/24|10.0.0.1|24|10.0.0.0/24",
    ),
    (
        "CIDR",
        "'10.0.0.0/8'",
        &["masklen({c})", "host({c})"],
        "8|10.0.0.0",
    ),
    (
        "MACADDR",
        "'08:00:2B:01:02:03'",
        &["{c}", "trunc({c})"],
        "08:00:2b:01:02:03|08:00:2b:00:00:00",
    ),
    ("BYTEA", "'\\x00ff61'", &["encode({c}, 'hex')"], "00ff61"),
    (
        "BIT(3)",
        "'101'",
        &["~ {c}", "{c} & B'100'", "{c}::int"],
        "010|100|5",
    ),
    ("VARBIT(5)", "'101'", &["~ {c}", "length({c})"], "010|3"),
    (
        "PG_LSN",
        "'16/B374D848'",
        &["{c} + 16", "{c} - t.c"],
        "16/B374D858|0",
    ),
    (
        "INTERVAL",
        "'90 minutes'",
        &["{c}", "{c} * 2", "{c} + {c}"],
        "01:30:00|03:00:00|03:00:00",
    ),
    (
        "DATE",
        "'2024-02-29'",
        &["{c} + 1", "{c} - t.c"],
        "2024-03-01|0",
    ),
    (
        "TIME",
        "'01:02:03.5'",
        &["{c} + interval '1 hour'"],
        "02:02:03.5",
    ),
    (
        "TIMETZ",
        "'01:02:03+02'",
        &["{c}", "{c} + interval '1 hour'"],
        "01:02:03+02|02:02:03+02",
    ),
    (
        "TIMESTAMP",
        "'2024-02-29 01:02:03'",
        &["{c} + interval '1 day'"],
        "2024-03-01 01:02:03",
    ),
    (
        "TIMESTAMPTZ",
        "'2024-02-29 01:02:03+02'",
        &["{c}", "{c} + interval '1 day'"],
        "2024-02-28 23:02:03+00|2024-02-29 23:02:03+00",
    ),
    (
        "mood",
        "'happy'",
        &[
            "{c}",
            "{c} > 'ok'",
            "{c} = 'happy'",
            "{c} = t.c",
            "to_jsonb({c})",
            "length({c}::text)",
            "enum_range({c})",
        ],
        "happy|true|true|true|\"happy\"|5|{sad,ok,happy}",
    ),
    ("mood", "NULL", &["{c} IS NULL"], "true"),
    ("amount", "2.5", &["{c}", "{c} * 2"], "2.50|5.00"),
    ("counter", "41", &["{c} + 1"], "42"),
    (
        "JSON",
        "'{\"b\": 1, \"a\": 2.50}'",
        &["{c} ->> 'a'", "{c} -> 'b'"],
        "2.50|1",
    ),
    (
        "JSONB",
        "'{\"b\": 1, \"a\": 2.50}'",
        &["{c} ->> 'a'", "({c} -> 'a')::numeric * 2"],
        "2.50|5.00",
    ),
    ("NUMERIC[]", "'{1.5,NULL}'", &["{c}[1] * 2"], "3.0"),
];

/// Each place of the action, with `{e}` for the expression and `{x}` for the
/// text that it should have.
const PLACES: [&str; 4] = [
    "SET a = {e}",
    "SET a = (SELECT {e})",
    "SET (a, b) = (SELECT {e}, 1)",
    "SET a = {e} WHERE {e} = '{x}'",
];

#[test]
fn should_keep_declared_array_types_in_a_conflict_row_subquery() {
    // Arrange
    let fixture = started(
        "excluded-array-subquery",
        &[
            "CREATE TABLE a (id INT PRIMARY KEY, c NUMERIC[], x NUMERIC, y NUMERIC)",
            "INSERT INTO a VALUES (1, '[0:1]={2.5,NULL}', NULL, NULL)",
        ],
    );

    // Act
    let query = "ON CONFLICT (id) DO UPDATE SET (x,y) = (SELECT a.c[0], excluded.c[1]) RETURNING x::text, y::text";
    let inputs = ["'{3.75}'", "'{}'", "NULL"];
    let rows = inputs
        .map(|value| fixture.rows(&format!("INSERT INTO a (id,c) VALUES (1,{value}) {query}")));

    // Assert
    assert_eq!(
        rows[0],
        [[
            Value::String("2.5".to_owned()),
            Value::String("3.75".to_owned())
        ]]
    );
    assert_eq!(rows[1], [[Value::String("2.5".to_owned()), Value::Null]]);
    assert_eq!(rows[2], [[Value::String("2.5".to_owned()), Value::Null]]);
}

#[test]
fn should_read_excluded_as_the_stored_column_for_every_type() {
    // Arrange
    let fixture = started(
        "excluded-types",
        &[
            "SET timezone = 'UTC'",
            "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')",
            "CREATE DOMAIN amount AS NUMERIC(10,2) CHECK (VALUE < 1000)",
            "CREATE DOMAIN counter AS INT",
        ],
    );
    let mut wrong = Vec::new();

    // Act
    for (data_type, value, expressions, expected) in TYPES {
        for sql in [
            "DROP TABLE IF EXISTS t".to_owned(),
            format!(
                "CREATE TABLE t (id INT PRIMARY KEY, c {data_type}, d {data_type}, a TEXT, b INT)"
            ),
            format!("INSERT INTO t (id, c) VALUES (1, {value})"),
        ] {
            run(&fixture, &sql);
        }
        let texts = joined(expressions);
        let upsert =
            format!("INSERT INTO t (id, c) VALUES (1, {value}) ON CONFLICT (id) DO UPDATE");
        for column in ["excluded.c", "t.c"] {
            for place in PLACES {
                let action = place
                    .replace("{e}", &texts)
                    .replace("{x}", &expected.replace('\'', "''"))
                    .replace("{c}", column);
                let found = text(&fixture, &format!("{upsert} {action} RETURNING a"));
                if found != expected {
                    wrong.push(format!("{data_type} {value}, {column}, {place}: {found}"));
                }
            }
            let copied = format!(
                "{upsert} SET d = {column} RETURNING (d::text IS NOT DISTINCT FROM c::text)::text"
            );
            let found = text(&fixture, &copied);
            if found != "true" {
                wrong.push(format!("{data_type} {value}, d = {column}: {found}"));
            }
        }
    }

    // Assert
    assert_eq!(wrong, Vec::<String>::new());
}

/// Upserts into `ac`, and the `n`, `m` and `w` of its rows afterwards. It
/// begins with `n` and `m` of 10 and `w` of 1 in the rows 1 and 2.
const UPSERTS: [(&str, &str); 24] = [
    ("(id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = excluded.n * 2", "1 5.0 10.00 1, 2 10 10.00 1"),
    ("(id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = ac.n + excluded.n * 2", "1 15.0 10.00 1, 2 10 10.00 1"),
    ("(id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = round(excluded.n)", "1 3 10.00 1, 2 10 10.00 1"),
    ("(id, m) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET m = excluded.m * 2", "1 10 5.00 1, 2 10 10.00 1"),
    ("(id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = 1 WHERE excluded.n * 2 > 1", "1 1 10.00 1, 2 10 10.00 1"),
    ("(id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = 1 WHERE excluded.n * 2 > 6", "1 10 10.00 1, 2 10 10.00 1"),
    ("(id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = excluded.n", "1 2.5 10.00 1, 2 10 10.00 1"),
    ("(id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = ac.n + excluded.n", "1 12.5 10.00 1, 2 10 10.00 1"),
    ("(id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = excluded.n * 2, m = excluded.n / 4", "1 5.0 0.63 1, 2 10 10.00 1"),
    ("(id, m) VALUES (1, 2.345) ON CONFLICT (id) DO UPDATE SET n = excluded.m * 2", "1 4.70 10.00 1, 2 10 10.00 1"),
    ("(id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = excluded.n::numeric * 2", "1 5.0 10.00 1, 2 10 10.00 1"),
    ("AS held (id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = held.n - excluded.n * 2", "1 5.0 10.00 1, 2 10 10.00 1"),
    (
        "(id, n) VALUES (1, 2.5), (2, 0.25), (3, -1) ON CONFLICT (id) DO UPDATE SET n = ac.n - excluded.n * 2",
        "1 5.0 10.00 1, 2 9.50 10.00 1, 3 -1 ~ 1.5",
    ),
    (
        "(id, n) SELECT id, v FROM src ON CONFLICT (id) DO UPDATE SET n = ac.n + excluded.n * 2 \
         WHERE excluded.n * 2 > 1",
        "1 15.0 10.00 1, 2 10 10.00 1, 3 4 ~ 1.5",
    ),
    (
        "(id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = (SELECT max(v) * excluded.n FROM src)",
        "1 10.0 10.00 1, 2 10 10.00 1",
    ),
    (
        "(id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = 1 \
         WHERE excluded.n * 2 > (SELECT max(v) FROM src)",
        "1 1 10.00 1, 2 10 10.00 1",
    ),
    (
        "(id, n, m) VALUES (1, 2.5, 3) ON CONFLICT (id) DO UPDATE \
         SET (n, m) = (SELECT excluded.n * 2, excluded.m * max(v) FROM src)",
        "1 5.0 12.00 1, 2 10 10.00 1",
    ),
    (
        "(id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE \
         SET n = CASE WHEN excluded.n > 2 THEN excluded.n * 2 ELSE 0 END",
        "1 5.0 10.00 1, 2 10 10.00 1",
    ),
    ("(id) VALUES (1) ON CONFLICT (id) DO UPDATE SET n = coalesce(excluded.n, 1.5) * 2", "1 3.0 10.00 1, 2 10 10.00 1"),
    ("(id) VALUES (1) ON CONFLICT (id) DO UPDATE SET n = excluded.n * 2", "1 ~ 10.00 1, 2 10 10.00 1"),
    ("(id) VALUES (1) ON CONFLICT (id) DO UPDATE SET w = ac.w + excluded.w * 2", "1 10 10.00 4.0, 2 10 10.00 1"),
    ("(id, n) VALUES (1, 2.5) ON CONFLICT (id) DO UPDATE SET n = twice(excluded.n)", "1 5.0 10.00 1, 2 10 10.00 1"),
    ("(id, a) VALUES (1, '10.0.0.1') ON CONFLICT (id) DO UPDATE SET n = excluded.a + 1 - '10.0.0.0'", "1 2 10.00 1, 2 10 10.00 1"),
    ("(id, a) VALUES (1, '10.0.0.1') ON CONFLICT (id) DO UPDATE SET n = 1 WHERE host(excluded.a) = '10.0.0.1'", "1 1 10.00 1, 2 10 10.00 1"),
];

const TABLES: [&str; 5] = [
    "CREATE FUNCTION twice(v NUMERIC) RETURNS NUMERIC IMMUTABLE AS 'v * 2'",
    "CREATE TABLE src (id INT PRIMARY KEY, v NUMERIC)",
    "INSERT INTO src VALUES (1, 2.5), (2, 0.25), (3, 4)",
    "CREATE TABLE ac (id INT PRIMARY KEY, n NUMERIC, m NUMERIC(10,2), w NUMERIC DEFAULT 1.5, a INET)",
    "INSERT INTO ac (id, n, m, w) VALUES (1, 10, 10, 1), (2, 10, 10, 1)",
];

const HELD: &str = "SELECT string_agg(concat_ws(' ', id::text, coalesce(n::text, '~'), \
     coalesce(m::text, '~'), coalesce(w::text, '~')), ', ' ORDER BY id) FROM ac";

#[test]
fn should_calculate_with_excluded_columns() {
    // Arrange
    let fixture = started("excluded-calculations", &TABLES);
    let mut found = Vec::new();

    // Act
    for (upsert, _) in UPSERTS {
        for sql in [
            "DELETE FROM ac",
            "INSERT INTO ac (id, n, m, w) VALUES (1, 10, 10, 1), (2, 10, 10, 1)",
        ] {
            run(&fixture, sql);
        }
        let error = fixture
            .execute(&format!("INSERT INTO ac {upsert}"))
            .err()
            .map(|error| error.to_string());
        found.push((upsert, error.unwrap_or_else(|| text(&fixture, HELD))));
    }

    // Assert
    let expected = UPSERTS.map(|(upsert, held)| (upsert, held.to_owned()));
    assert_eq!(found, expected);
}

#[test]
fn should_return_what_an_upsert_calculated_with_excluded() {
    // Arrange
    let fixture = started("excluded-returning", &TABLES);

    // Act
    let returned = fixture.rows(
        "INSERT INTO ac (id, n, m) VALUES (1, 2.5, 3), (2, -1.5, 4) ON CONFLICT (id) DO UPDATE \
         SET n = excluded.n * 2, m = ac.m + excluded.m / 8 \
         RETURNING n::text, m::text, round(n)::text, (n > 4)::text",
    );

    // Assert
    let row = |texts: [&str; 4]| texts.map(|text| Value::String(text.to_owned())).to_vec();
    assert_eq!(
        returned,
        [
            row(["5.0", "10.38", "5", "true"]),
            row(["-3.0", "10.50", "-3", "false"])
        ]
    );
}

#[test]
fn should_find_an_excluded_json_value_in_its_own_array() {
    // Arrange
    let fixture = started(
        "excluded-json-search",
        &["CREATE TABLE f_j (n INT PRIMARY KEY, j JSONB, k INT, x INT)"],
    );
    let documents = [
        "2.50",
        "2",
        "0",
        "-7",
        "true",
        "\"s\"",
        "{\"a\": 2.5}",
        "[1, 2]",
    ];
    let conditions = [
        "EXCLUDED.j = ANY(ARRAY[EXCLUDED.j])",
        "EXCLUDED.j = ANY(ARRAY[f_j.j])",
        "f_j.j = ANY(ARRAY['9'::jsonb, EXCLUDED.j])",
        "array_position(ARRAY[EXCLUDED.j], f_j.j) = 1",
        "array_position(ARRAY[f_j.j], EXCLUDED.j) = 1",
    ];

    // Act
    let mut missed = Vec::new();
    for document in documents {
        for condition in conditions {
            run(&fixture, "DELETE FROM f_j");
            run(
                &fixture,
                &format!("INSERT INTO f_j VALUES (1, '{document}', 0, 0)"),
            );
            run(
                &fixture,
                &format!(
                    "INSERT INTO f_j (n, j) VALUES (1, '{document}') ON CONFLICT (n) DO UPDATE \
                     SET (k, x) = (SELECT CASE WHEN {condition} THEN 1 ELSE 2 END, 3)"
                ),
            );
            let found = text(&fixture, "SELECT k::text FROM f_j");
            if found != "1" {
                missed.push(format!("{document}: {condition}: {found}"));
            }
        }
    }

    // Assert
    assert_eq!(missed, Vec::<String>::new());
}

#[test]
fn should_convert_an_excluded_special_number_to_float() {
    // Arrange
    let fixture = started(
        "excluded-special-float",
        &[
            "CREATE TABLE f_n (n INT PRIMARY KEY, nu NUMERIC, r TEXT)",
            "INSERT INTO f_n VALUES (1, 1, '-')",
        ],
    );
    let numbers = ["NaN", "Infinity", "-Infinity", "1.5"];

    // Act
    let found = numbers.map(|number| {
        let upsert = format!(
            "INSERT INTO f_n (n, nu) VALUES (1, '{number}') ON CONFLICT (n) DO UPDATE \
             SET r = EXCLUDED.nu::float8::text, nu = EXCLUDED.nu RETURNING r"
        );
        [
            text(&fixture, &upsert),
            text(&fixture, "SELECT nu::float8::text FROM f_n"),
        ]
    });

    // Assert
    assert_eq!(
        found,
        numbers.map(|number| [(); 2].map(|()| number.to_owned()))
    );
}
