//! Dates and times are read in the time zone, date order and clock of the
//! session, whichever statement brings them.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::sql::ast::{CopyFormat, CopyStatement};
use cassie::types::Value;

const NEW_YORK: &str = "SET TIME ZONE 'America/New_York'";
const DAY_FIRST: &str = "SET DateStyle = 'ISO, DMY'";

fn text(text: &str) -> Value {
    Value::String(text.to_owned())
}

fn run(fixture: &SqlFixture, statements: &[&str]) {
    for sql in statements {
        fixture.execute(sql).expect(sql);
    }
}

#[test]
fn should_convert_a_proposed_value_in_the_time_zone_of_the_session() {
    // Arrange
    for (proposed, assignment, column, expected) in [
        ("ts", "z = EXCLUDED.ts", "z", "2026-07-04 23:00:00-04"),
        ("z", "ts = EXCLUDED.z", "ts", "2026-07-04 23:00:00"),
        ("z", "d = EXCLUDED.z", "d", "2026-07-04"),
        (
            "z",
            "z = EXCLUDED.z + interval '1 day'",
            "z",
            "2026-07-05 23:00:00-04",
        ),
        (
            "z",
            "d = '2000-01-01' WHERE EXCLUDED.z > '2026-07-04 22:59'",
            "d",
            "2000-01-01",
        ),
    ] {
        let fixture = sql_fixture(
            "session-input-proposed",
            &[
                NEW_YORK,
                "CREATE TABLE e (id BIGINT PRIMARY KEY, ts TIMESTAMP, z TIMESTAMPTZ, d DATE)",
                "INSERT INTO e (id) VALUES (1)",
            ],
        );

        // Act
        let upsert = format!(
            "INSERT INTO e (id, {proposed}) VALUES (1, '2026-07-04 23:00') \
             ON CONFLICT (id) DO UPDATE SET {assignment}"
        );
        fixture.execute(&upsert).expect(&upsert);

        // Assert
        let stored = fixture.rows(&format!("SELECT {column}::text FROM e"));
        assert_eq!(stored, [[text(expected)]], "{assignment}");
    }
}

#[test]
fn should_copy_dates_as_the_session_reads_them() {
    // Arrange
    let fixture = sql_fixture(
        "session-input-copy",
        &[
            NEW_YORK,
            DAY_FIRST,
            "CREATE TABLE c (z TIMESTAMPTZ, d DATE, ts TIMESTAMP, k TIMETZ, az TIMESTAMPTZ[])",
        ],
    );
    let statement = CopyStatement {
        table: "c".to_owned(),
        columns: Vec::new(),
        format: CopyFormat::Csv,
        header: false,
    };
    let row = b"2026-01-05 10:00,05/01/2026,05/01/2026 10:00,10:00,{2026-01-05 10:00}\n";

    // Act
    let copied = fixture
        .cassie
        .copy_from_csv_stdin(&fixture.session, &statement, row);

    // Assert
    assert!(copied.is_ok(), "{copied:?}");
    assert_eq!(
        fixture.rows("SELECT z::text, d::text, ts::text, k::text, az[1]::text FROM c"),
        [[
            text("2026-01-05 10:00:00-05"),
            text("2026-01-05"),
            text("2026-01-05 10:00:00"),
            text("10:00:00-05"),
            text("2026-01-05 10:00:00-05"),
        ]]
    );
}

#[test]
fn should_read_a_bound_date_as_the_session_does() {
    // Arrange
    let fixture = sql_fixture(
        "session-input-bound",
        &[
            NEW_YORK,
            DAY_FIRST,
            "CREATE TABLE b (id BIGINT PRIMARY KEY, d DATE, ts TIMESTAMP, ad DATE[], az TIMESTAMPTZ[])",
        ],
    );
    let bound = |sql: &str, params: &[&str]| {
        let params = params.iter().map(|param| text(param)).collect();
        fixture
            .cassie
            .execute_sql(&fixture.session, sql, params)
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    };

    // Act
    bound(
        "INSERT INTO b VALUES (1, $1, $2, $3, $4)",
        &[
            "28/02/2026",
            "05/01/2026 10:00",
            "{05/01/2026}",
            "{2026-01-05 10:00}",
        ],
    );
    let by_date = bound("SELECT id FROM b WHERE d = $1", &["28/02/2026"]);
    let by_time = bound("SELECT id FROM b WHERE ts = $1", &["05/01/2026 10:00"]);

    // Assert
    assert_eq!(
        fixture.rows("SELECT d::text, ts::text, ad[1]::text, az[1]::text FROM b"),
        [[
            text("2026-02-28"),
            text("2026-01-05 10:00:00"),
            text("2026-01-05"),
            text("2026-01-05 10:00:00-05"),
        ]]
    );
    assert_eq!(by_date.rows(), [[Value::Int64(1)]]);
    assert_eq!(by_time.rows(), [[Value::Int64(1)]]);
}

#[test]
fn should_refuse_a_date_that_the_session_cannot_read() {
    // Arrange
    let fixture = sql_fixture(
        "session-input-refused",
        &[
            DAY_FIRST,
            "CREATE TABLE r (id BIGINT PRIMARY KEY, d DATE, z TIMESTAMPTZ)",
            "INSERT INTO r (id) VALUES (1)",
        ],
    );

    for sql in [
        "INSERT INTO r (id, d) VALUES (2, '02/28/2026')",
        "INSERT INTO r (id, z) SELECT 3, '02/28/2026 10:00'",
        "UPDATE r SET d = '02/28/2026'",
        "INSERT INTO r (id) VALUES (1) ON CONFLICT (id) DO UPDATE SET d = '02/28/2026'",
        "ALTER TABLE r ALTER COLUMN d SET DEFAULT '02/28/2026'",
    ] {
        // Act
        let refused = fixture.error(sql);

        // Assert
        assert!(
            refused.to_string().contains("out of range"),
            "{sql}: {refused}"
        );
    }
    assert_eq!(
        fixture.rows("SELECT id, d FROM r"),
        [[Value::Int64(1), Value::Null]]
    );
}

#[test]
fn should_read_every_default_in_the_session_that_declares_it() {
    // Arrange
    let fixture = sql_fixture("session-input-defaults", &[]);
    run(
        &fixture,
        &[
            NEW_YORK,
            DAY_FIRST,
            "CREATE DOMAIN due AS TIMESTAMPTZ DEFAULT '05/01/2026 10:00'",
            "CREATE TABLE f (id BIGINT, v due, az TIMESTAMPTZ[] DEFAULT '{2026-01-05 10:00}')",
            "SET TIME ZONE 'UTC'",
            "SET DateStyle = 'ISO, MDY'",
        ],
    );

    // Act
    run(&fixture, &["INSERT INTO f (id) VALUES (1)"]);

    // Assert
    let instant = text("2026-01-05 15:00:00+00");
    assert_eq!(
        fixture.rows("SELECT v::text, az[1]::text FROM f"),
        [[instant.clone(), instant]]
    );
}

#[test]
fn should_read_the_fields_of_an_assigned_record_in_the_session() {
    // Arrange
    let fixture = sql_fixture(
        "session-input-record",
        &[
            "CREATE TYPE moment AS (z TIMESTAMPTZ, d DATE)",
            "CREATE TABLE m (id BIGINT PRIMARY KEY, v moment)",
        ],
    );

    // Act
    run(
        &fixture,
        &[
            NEW_YORK,
            DAY_FIRST,
            "INSERT INTO m VALUES (1, ROW('2026-01-05 10:00', '05/01/2026'))",
            "INSERT INTO m VALUES (2, '(2026-01-05 10:00,05/01/2026)')",
        ],
    );

    // Assert
    let stored = fixture.rows("SELECT (v).z::text, (v).d::text FROM m ORDER BY id");
    let moment = vec![text("2026-01-05 10:00:00-05"), text("2026-01-05")];
    assert_eq!(stored, [moment.clone(), moment]);
}
