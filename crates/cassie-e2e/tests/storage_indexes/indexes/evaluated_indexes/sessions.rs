//! An index holds the same rows and keys for a session of any time zone, date
//! order or interval style.

use super::{ids, outcome, plan, run};
use crate::support_sql_fixture::sql_fixture;

const BERLIN: &str = "SET TIME ZONE 'Europe/Berlin'";
const UTC: &str = "SET TIME ZONE 'UTC'";
const NOT_IMMUTABLE: &str = "42P17";

const EVENTS: &str = "CREATE TABLE events (id BIGINT PRIMARY KEY, tenant_id BIGINT NOT NULL, \
     occurred_at TIMESTAMPTZ NOT NULL)";

#[test]
fn should_return_a_row_in_another_time_zone_than_that_of_the_index() {
    // Arrange
    let recent = "tenant_id = 5 AND occurred_at >= '2024-01-01'";
    let select = format!("SELECT id FROM events WHERE {recent} ORDER BY id");
    for index in [
        "SELECT 1",
        "CREATE INDEX events_recent ON events (tenant_id) WHERE occurred_at >= '2024-01-01'",
        "CREATE INDEX events_at ON events (occurred_at)",
    ] {
        let fixture = sql_fixture(
            "evaluated-index-zone",
            &[
                EVENTS,
                index,
                "INSERT INTO events VALUES (1, 5, '2023-12-31T23:30:00Z')",
                "INSERT INTO events VALUES (2, 5, '2023-12-31T22:30:00Z')",
            ],
        );

        // Act
        let in_utc = ids(&fixture, &select);
        run(&fixture, &[BERLIN]);
        let in_berlin = ids(&fixture, &select);
        run(
            &fixture,
            &[&format!("UPDATE events SET tenant_id = 6 WHERE {recent}")],
        );
        let updated = ids(&fixture, "SELECT id FROM events WHERE tenant_id = 6");
        run(
            &fixture,
            &["DELETE FROM events WHERE tenant_id = 6 AND occurred_at >= '2024-01-01'"],
        );
        let left = ids(&fixture, "SELECT id FROM events");

        // Assert
        assert_eq!(in_utc, Ok(vec![]), "{index}");
        assert_eq!(in_berlin, Ok(vec![1]), "{index}");
        assert_eq!(updated, Ok(vec![1]), "{index}");
        assert_eq!(left, Ok(vec![2]), "{index}");
    }
}

#[test]
fn should_fix_the_constant_of_an_index_condition_when_it_is_created() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-fixed-constant",
        &[
            EVENTS,
            BERLIN,
            "CREATE UNIQUE INDEX one_recent ON events (tenant_id) \
             WHERE occurred_at >= '2024-01-01'",
            UTC,
        ],
    );

    // Act
    let before = outcome(
        &fixture,
        "INSERT INTO events VALUES (1, 5, '2023-12-31T22:30:00Z'), \
         (2, 5, '2023-12-31T22:45:00Z')",
    );
    let first = outcome(
        &fixture,
        "INSERT INTO events VALUES (3, 5, '2023-12-31T23:15:00Z')",
    );
    let second = outcome(
        &fixture,
        "INSERT INTO events VALUES (4, 5, '2023-12-31T23:30:00Z')",
    );

    // Assert
    assert_eq!(
        [before, first, second],
        ["ok", "ok", "23505"].map(str::to_owned)
    );
}

#[test]
fn should_keep_the_day_of_a_relative_date_in_an_index_condition() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-relative-date",
        &[
            EVENTS,
            "CREATE UNIQUE INDEX one_upcoming ON events (tenant_id) WHERE occurred_at >= 'today'",
            "INSERT INTO events VALUES (1, 5, '2020-01-01Z'), (2, 5, '2020-01-02Z')",
        ],
    );

    // Act
    let first = outcome(&fixture, "INSERT INTO events VALUES (3, 5, '2999-01-01Z')");
    let second = outcome(&fixture, "INSERT INTO events VALUES (4, 5, '2999-01-02Z')");
    let upcoming = ids(
        &fixture,
        "SELECT id FROM events WHERE tenant_id = 5 AND occurred_at >= 'today'",
    );

    // Assert
    assert_eq!([first, second], ["ok", "23505"].map(str::to_owned));
    assert_eq!(upcoming, Ok(vec![3]));
}

#[test]
fn should_compare_the_constant_of_an_expression_in_the_zone_of_the_query() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-expression-constant",
        &[
            "CREATE TABLE c (id INT PRIMARY KEY, z TIMESTAMPTZ)",
            BERLIN,
            "CREATE INDEX c_i ON c ((coalesce(z, '2024-01-01')))",
            "INSERT INTO c VALUES (1, NULL)",
            UTC,
        ],
    );
    let select = "SELECT id FROM c WHERE coalesce(z, '2024-01-01') = '2024-01-01 00:00+00'";

    // Act
    let in_utc = ids(&fixture, select);
    run(&fixture, &[BERLIN]);
    let in_berlin = ids(&fixture, select);

    // Assert
    assert_eq!([in_utc, in_berlin], [Ok(vec![1]), Ok(vec![])]);
}

#[test]
fn should_use_a_partial_index_for_the_same_instant_only() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-same-instant",
        &[
            EVENTS,
            BERLIN,
            "CREATE INDEX events_recent ON events (tenant_id) WHERE occurred_at >= '2024-01-01'",
            "INSERT INTO events VALUES (1, 5, '2023-12-31T23:30:00Z')",
            UTC,
        ],
    );
    let same = "SELECT id FROM events \
         WHERE tenant_id = 5 AND occurred_at >= '2023-12-31T23:00:00Z'";
    let later = "SELECT id FROM events WHERE tenant_id = 5 AND occurred_at >= '2024-01-01'";

    // Act
    let plans = [same, later].map(|sql| plan(&fixture, sql));
    let rows = [same, later].map(|sql| ids(&fixture, sql));

    // Assert
    assert!(plans[0].contains("events_recent"), "{}", plans[0]);
    assert!(!plans[1].contains("events_recent"), "{}", plans[1]);
    assert_eq!(rows, [Ok(vec![1]), Ok(vec![])]);
}

#[test]
fn should_infer_a_partial_index_for_the_same_instant_only() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-inferred-instant",
        &[
            EVENTS,
            BERLIN,
            "CREATE UNIQUE INDEX one_recent ON events (tenant_id) \
             WHERE occurred_at >= '2024-01-01'",
            "INSERT INTO events VALUES (1, 5, '2024-01-01T00:30:00Z')",
        ],
    );
    let upsert = |since: &str| {
        format!(
            "INSERT INTO events VALUES (2, 5, '2024-01-01T01:30:00Z') \
             ON CONFLICT (tenant_id) WHERE occurred_at >= '{since}' DO NOTHING"
        )
    };

    // Act
    let in_berlin = outcome(&fixture, &upsert("2024-01-01"));
    run(&fixture, &[UTC]);
    let in_utc = outcome(&fixture, &upsert("2024-01-01"));
    let same = outcome(&fixture, &upsert("2023-12-31T23:00:00Z"));

    // Assert
    assert_eq!(
        [in_berlin, in_utc, same],
        ["ok", "42P10", "ok"].map(str::to_owned)
    );
    assert_eq!(ids(&fixture, "SELECT id FROM events"), Ok(vec![1]));
}

#[test]
fn should_read_a_date_in_an_index_condition_in_the_order_of_the_session() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-date-order",
        &[
            "CREATE TABLE days (id INT PRIMARY KEY, k INT, d DATE)",
            "SET DateStyle = 'ISO, DMY'",
            "CREATE INDEX days_recent ON days (k) WHERE d >= '05/01/2026'",
            "INSERT INTO days VALUES (1, 1, '2026-02-01'), (2, 1, '2026-06-01')",
        ],
    );
    let recent = "SELECT id FROM days WHERE k = 1 AND d >= '05/01/2026' ORDER BY id";

    // Act
    let from_january = ids(&fixture, recent);
    run(&fixture, &["SET DateStyle = 'ISO, MDY'"]);
    let from_may = ids(&fixture, recent);

    // Assert
    assert_eq!(from_january, Ok(vec![1, 2]));
    assert_eq!(from_may, Ok(vec![2]));
}

#[test]
fn should_refuse_an_index_that_depends_on_a_session_setting() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-refused",
        &[
            "CREATE DOMAIN moment AS TIMESTAMPTZ",
            "CREATE TYPE stay AS (room INT, since DATE)",
            "CREATE TYPE pair AS (a INT, b TEXT)",
            "CREATE TYPE mood AS ENUM ('sad', 'happy')",
            "CREATE TABLE s (id INT PRIMARY KEY, z TIMESTAMPTZ, ts TIMESTAMP, d DATE, \
             i INTERVAL, t TEXT, r REGCLASS, zs TIMESTAMPTZ[], ds DATE[], m moment, c stay, \
             p pair, e mood, es mood[])",
        ],
    );
    let expressions = [
        "z::date",
        "z::time",
        "z::timestamp",
        "z::text",
        "ts::timestamptz",
        "d::timestamptz",
        "ts::text",
        "d::text",
        "i::text",
        "zs::text",
        "t::date",
        "t::timestamptz",
        "d || 'x'",
        "concat(t, z)",
        "z = d",
        "z > ts",
        "z + INTERVAL '1 day'",
        "coalesce(t, d::text)",
        "CASE WHEN z > d THEN 1 ELSE 2 END",
        "CASE z WHEN d THEN 1 END",
        "t::time",
        "t::interval",
        "z::timetz",
        "t::regclass",
        "r::text",
        "zs[1]::date",
        "ds::text",
        "m::text",
        "c::text",
        // `ALTER TYPE` can change what these are written as.
        "p::text",
        "e::text",
        "es::text",
        "lower(e::text)",
        "t::mood",
    ];
    let conditions = [
        "z::date = '2024-01-01'",
        "z > ts",
        "d::text = '2024-01-01'",
        "z BETWEEN d AND d",
        "z IN (d)",
        "z IS DISTINCT FROM d",
        "(z, id) > (d, 1)",
        "e::text = 'happy'",
    ];

    // Act
    let mut accepted = Vec::new();
    for (position, expression) in expressions.iter().enumerate() {
        let sql = format!("CREATE INDEX e_{position} ON s (({expression}))");
        accepted.push((*expression, outcome(&fixture, &sql)));
    }
    for (position, condition) in conditions.iter().enumerate() {
        let sql = format!("CREATE INDEX c_{position} ON s (id) WHERE {condition}");
        accepted.push((*condition, outcome(&fixture, &sql)));
    }
    accepted.retain(|(_, outcome)| outcome != NOT_IMMUTABLE);

    // Assert
    assert_eq!(accepted, Vec::<(&str, String)>::new());
}

#[test]
fn should_accept_an_index_that_means_the_same_in_every_session() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-accepted",
        &[
            "CREATE TYPE pair AS (a INT, b TEXT)",
            "CREATE TYPE mood AS ENUM ('sad', 'happy')",
            "CREATE TABLE s (id INT PRIMARY KEY, n NUMERIC, z TIMESTAMPTZ, ts TIMESTAMP, \
             d DATE, i INTERVAL, t TEXT, b BYTEA, f DOUBLE PRECISION, p pair, e mood)",
        ],
    );
    let expressions = [
        "ts::date",
        "ts::time",
        "d::timestamp",
        "n::text",
        "id::text",
        "t::int",
        "b::text",
        "f::text",
        "d + 1",
        "ts + INTERVAL '1 day'",
        "i * 2",
        "z IS NULL",
        "coalesce(z, '2024-01-01T00:00:00Z')",
        "coalesce(z, '2024-01-01')",
        "p IS NULL",
        "e = 'happy'",
        "e = 'happy'::mood",
        "coalesce(e, 'happy')",
    ];

    // Act
    let mut refused = Vec::new();
    for (position, expression) in expressions.iter().enumerate() {
        let sql = format!("CREATE INDEX e_{position} ON s (({expression}))");
        refused.push((*expression, outcome(&fixture, &sql)));
    }
    refused.retain(|(_, outcome)| outcome != "ok");

    // Assert
    assert_eq!(refused, Vec::<(&str, String)>::new());
}
