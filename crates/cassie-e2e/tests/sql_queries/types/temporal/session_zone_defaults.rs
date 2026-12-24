//! Clock defaults and domain checks read the session time zone (#2022).
//!
//! `Pacific/Kiritimati` is 14 hours ahead of UTC and `Etc/GMT+12` 12 hours
//! behind it, so at every instant one of them has another date than UTC.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::sql::ast::{CopyFormat, CopyStatement};
use cassie::types::Value;

const ZONES: [&str; 2] = ["Pacific/Kiritimati", "Etc/GMT+12"];

fn in_zone(zone: &str, label: &str, setup: &[&str]) -> SqlFixture {
    let set_zone = format!("SET TIME ZONE '{zone}'");
    let mut statements = vec![set_zone.as_str()];
    statements.extend_from_slice(setup);
    sql_fixture(label, &statements)
}

fn run(fixture: &SqlFixture, statements: &[&str]) {
    for sql in statements {
        fixture
            .execute(sql)
            .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"));
    }
}

/// One row of booleans.
fn flags(fixture: &SqlFixture, sql: &str) -> Vec<Value> {
    fixture.rows(sql).into_iter().next().expect("one row")
}

fn all_true(count: usize) -> Vec<Value> {
    vec![Value::Bool(true); count]
}

#[test]
fn should_store_the_session_date_for_a_current_date_default() {
    for zone in ZONES {
        // Arrange
        let fixture = in_zone(
            zone,
            "issue-2022-current-date",
            &["CREATE TABLE d (id INT, day DATE DEFAULT CURRENT_DATE)"],
        );

        // Act
        run(&fixture, &["BEGIN", "INSERT INTO d (id) VALUES (1)"]);
        let found = flags(&fixture, "SELECT day = CURRENT_DATE FROM d");

        // Assert
        assert_eq!(found, all_true(1), "{zone}");
    }
}

#[test]
fn should_store_the_local_time_for_a_timestamp_default() {
    for zone in ZONES {
        // Arrange
        let fixture = in_zone(
            zone,
            "issue-2022-local-timestamp",
            &[
                "CREATE TABLE d (id INT, local_at TIMESTAMP DEFAULT LOCALTIMESTAMP, \
               from_now TIMESTAMP DEFAULT now(), at TIMESTAMPTZ DEFAULT now())",
            ],
        );

        // Act
        run(&fixture, &["BEGIN", "INSERT INTO d (id) VALUES (1)"]);
        let found = flags(
            &fixture,
            "SELECT local_at = LOCALTIMESTAMP, from_now = LOCALTIMESTAMP, at = now() FROM d",
        );

        // Assert
        assert_eq!(found, all_true(3), "{zone}");
    }
}

#[test]
fn should_store_the_session_date_when_an_update_sets_the_default() {
    for zone in ZONES {
        // Arrange
        let fixture = in_zone(
            zone,
            "issue-2022-update-default",
            &[
                "CREATE TABLE d (id INT, day DATE DEFAULT CURRENT_DATE)",
                "INSERT INTO d VALUES (1, '2000-01-01')",
            ],
        );

        // Act
        run(&fixture, &["BEGIN", "UPDATE d SET day = DEFAULT"]);
        let found = flags(&fixture, "SELECT day = CURRENT_DATE FROM d");

        // Assert
        assert_eq!(found, all_true(1), "{zone}");
    }
}

#[test]
fn should_store_the_session_date_in_copied_rows() {
    for zone in ZONES {
        // Arrange
        let fixture = in_zone(
            zone,
            "issue-2022-copy",
            &["CREATE TABLE d (id INT, day DATE DEFAULT CURRENT_DATE)"],
        );
        let copy = CopyStatement {
            table: "d".to_string(),
            columns: vec!["id".to_string()],
            format: CopyFormat::Csv,
            header: false,
        };

        // Act
        run(&fixture, &["BEGIN"]);
        let copied = fixture
            .cassie
            .copy_from_csv_stdin(&fixture.session, &copy, b"1\n2\n")
            .expect("copy rows");
        let found = flags(
            &fixture,
            "SELECT COUNT(*) = 2 FROM d WHERE day = CURRENT_DATE",
        );

        // Assert
        assert_eq!(copied, 2);
        assert_eq!(found, all_true(1), "{zone}");
    }
}

#[test]
fn should_backfill_the_session_time_when_a_column_is_added() {
    for zone in ZONES {
        // Arrange
        let fixture = in_zone(
            zone,
            "issue-2022-add-column",
            &["CREATE TABLE d (id INT)", "INSERT INTO d VALUES (1)"],
        );

        // Act
        run(
            &fixture,
            &[
                "ALTER TABLE d ADD COLUMN day DATE DEFAULT CURRENT_DATE",
                "ALTER TABLE d ADD COLUMN local_at TIMESTAMP DEFAULT LOCALTIMESTAMP",
            ],
        );
        let found = flags(
            &fixture,
            "SELECT day = CURRENT_DATE, local_at <= LOCALTIMESTAMP, \
             local_at > LOCALTIMESTAMP - INTERVAL '1 hour' FROM d",
        );

        // Assert
        assert_eq!(found, all_true(3), "{zone}");
    }
}

#[test]
fn should_store_the_session_date_for_a_domain_default() {
    for zone in ZONES {
        // Arrange
        let fixture = in_zone(
            zone,
            "issue-2022-domain-default",
            &[
                "CREATE DOMAIN local_day AS DATE DEFAULT CURRENT_DATE",
                "CREATE TABLE d (id INT, day local_day)",
            ],
        );

        // Act
        run(&fixture, &["BEGIN", "INSERT INTO d (id) VALUES (1)"]);
        let found = flags(&fixture, "SELECT day = CURRENT_DATE FROM d");

        // Assert
        assert_eq!(found, all_true(1), "{zone}");
    }
}

#[test]
fn should_evaluate_domain_checks_with_the_session_clock() {
    for zone in ZONES {
        // Arrange
        let fixture = in_zone(
            zone,
            "issue-2022-domain-check",
            &[
                "CREATE DOMAIN past_at AS TIMESTAMPTZ CHECK (VALUE <= now())",
                "CREATE DOMAIN today AS DATE CHECK (VALUE = CURRENT_DATE)",
                "CREATE TABLE d (at past_at, day today)",
            ],
        );

        // Act
        run(&fixture, &["BEGIN"]);
        let inserted = fixture.execute("INSERT INTO d VALUES (now(), CURRENT_DATE)");
        let cast = fixture.execute("SELECT now()::past_at, CURRENT_DATE::today");

        // Assert
        assert!(inserted.is_ok(), "{zone}: {inserted:?}");
        assert!(cast.is_ok(), "{zone}: {cast:?}");
    }
}

#[test]
fn should_keep_the_instant_of_a_timestamptz_default_across_zones() {
    // Arrange
    let fixture = in_zone(
        "Pacific/Kiritimati",
        "issue-2022-instant",
        &["CREATE TABLE d (id INT, at TIMESTAMPTZ DEFAULT now())"],
    );
    run(&fixture, &["INSERT INTO d (id) VALUES (1)"]);

    // Act
    run(&fixture, &["SET TIME ZONE 'UTC'"]);
    let found = flags(
        &fixture,
        "SELECT at <= now(), at > now() - INTERVAL '1 hour' FROM d",
    );

    // Assert
    assert_eq!(found, all_true(2));
}
