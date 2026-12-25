//! Each `WITH` query of a statement runs once, and every reader gets its rows
//! (#2131). The rows are those PostgreSQL 18.6 returns.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 6] = [
    "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE log (id INT)",
    "CREATE SEQUENCE q",
    "INSERT INTO held VALUES (1, 10), (2, 20)",
    "INSERT INTO src VALUES (1, 100), (2, 200)",
];

type Ints = &'static [&'static [i64]];

/// A statement and what PostgreSQL returns and keeps for it.
struct Case {
    sql: &'static str,
    returned: Ints,
    held: Ints,
    src: Ints,
    log: Ints,
    next: i64,
}

const HELD_AS_SET: Ints = &[&[1, 10], &[2, 20]];
const SRC_AS_SET: Ints = &[&[1, 100], &[2, 200]];

/// A volatile query with several readers, or with a reader that could run once
/// for each row.
const VOLATILE: [Case; 8] = [
    Case {
        sql: "WITH s AS (SELECT nextval('q') AS n) \
              INSERT INTO log SELECT n FROM s RETURNING id, (SELECT n FROM s)",
        returned: &[&[1, 1]],
        held: HELD_AS_SET,
        src: SRC_AS_SET,
        log: &[&[1]],
        next: 2,
    },
    Case {
        sql: "WITH s AS (SELECT nextval('q') AS n) \
              UPDATE held SET v = (SELECT n FROM s) RETURNING v, (SELECT n FROM s)",
        returned: &[&[1, 1], &[1, 1]],
        held: &[&[1, 1], &[2, 1]],
        src: SRC_AS_SET,
        log: &[],
        next: 2,
    },
    Case {
        sql: "WITH s AS (SELECT nextval('q') AS n) \
              DELETE FROM held WHERE (SELECT n FROM s) > 0 RETURNING (SELECT n FROM s)",
        returned: &[&[1], &[1]],
        held: &[],
        src: SRC_AS_SET,
        log: &[],
        next: 2,
    },
    Case {
        sql: "WITH s AS (SELECT nextval('q') AS n) MERGE INTO held USING src \
              ON src.id = held.id WHEN MATCHED THEN UPDATE SET v = (SELECT n FROM s) \
              RETURNING held.v, (SELECT n FROM s)",
        returned: &[&[1, 1], &[1, 1]],
        held: &[&[1, 1], &[2, 1]],
        src: SRC_AS_SET,
        log: &[],
        next: 2,
    },
    Case {
        sql: "WITH s AS (SELECT nextval('q') AS n) INSERT INTO held VALUES (1, 0), (2, 0), (3, 0) \
              ON CONFLICT (id) DO UPDATE SET v = (SELECT n FROM s)",
        returned: &[],
        held: &[&[1, 1], &[2, 1], &[3, 0]],
        src: SRC_AS_SET,
        log: &[],
        next: 2,
    },
    Case {
        sql: "WITH s AS (SELECT nextval('q') AS n) \
              INSERT INTO log VALUES ((SELECT n FROM s)), ((SELECT n + 10 FROM s))",
        returned: &[],
        held: HELD_AS_SET,
        src: SRC_AS_SET,
        log: &[&[1], &[11]],
        next: 2,
    },
    // A data-changing query and the statement read the same rows.
    Case {
        sql: "WITH s AS (SELECT nextval('q') AS n), \
              u AS (INSERT INTO log SELECT n FROM s RETURNING id) \
              INSERT INTO held SELECT s.n + 100, u.id FROM s, u RETURNING *",
        returned: &[&[101, 1]],
        held: &[&[1, 10], &[2, 20], &[101, 1]],
        src: SRC_AS_SET,
        log: &[&[1]],
        next: 2,
    },
    Case {
        sql: "WITH s AS (SELECT nextval('q') AS n), \
              a AS (INSERT INTO log SELECT n FROM s RETURNING id) \
              SELECT a.id, s.n, (SELECT n FROM s) FROM a, s",
        returned: &[&[1, 1, 1]],
        held: HELD_AS_SET,
        src: SRC_AS_SET,
        log: &[&[1]],
        next: 2,
    },
];

/// A data-changing query that reads an earlier one of the list.
const CHAINS: [Case; 5] = [
    Case {
        sql: "WITH a AS (DELETE FROM src WHERE id = 2 RETURNING id, v), \
              b AS (UPDATE held SET v = a.v FROM a WHERE a.id = held.id \
              RETURNING held.id, held.v) SELECT * FROM b",
        returned: &[&[2, 200]],
        held: &[&[1, 10], &[2, 200]],
        src: &[&[1, 100]],
        log: &[],
        next: 1,
    },
    Case {
        sql: "WITH a AS (INSERT INTO log VALUES (7) RETURNING id), \
              b AS (DELETE FROM held USING a WHERE held.id = a.id - 6 RETURNING held.id) \
              INSERT INTO log SELECT id + 100 FROM b RETURNING id",
        returned: &[&[101]],
        held: &[&[2, 20]],
        src: SRC_AS_SET,
        log: &[&[7], &[101]],
        next: 1,
    },
    Case {
        sql: "WITH a AS (INSERT INTO log VALUES (7) RETURNING id), \
              b AS (INSERT INTO held VALUES (1, 0) ON CONFLICT (id) \
              DO UPDATE SET v = (SELECT id FROM a) RETURNING v) SELECT * FROM b",
        returned: &[&[7]],
        held: &[&[1, 7], &[2, 20]],
        src: SRC_AS_SET,
        log: &[&[7]],
        next: 1,
    },
    Case {
        sql: "WITH a AS (DELETE FROM src RETURNING id, v), \
              b AS (MERGE INTO held USING a ON a.id = held.id \
              WHEN MATCHED THEN UPDATE SET v = a.v RETURNING held.id, held.v) \
              SELECT * FROM b ORDER BY id",
        returned: &[&[1, 100], &[2, 200]],
        held: &[&[1, 100], &[2, 200]],
        src: &[],
        log: &[],
        next: 1,
    },
    Case {
        sql: "WITH a AS (INSERT INTO log VALUES (7) RETURNING id), \
              w AS (SELECT id + 1 AS id FROM a), \
              b AS (INSERT INTO log SELECT id FROM w RETURNING id) SELECT * FROM b",
        returned: &[&[8]],
        held: HELD_AS_SET,
        src: SRC_AS_SET,
        log: &[&[7], &[8]],
        next: 1,
    },
];

/// Controls: an unread volatile query does not run, and the list of a
/// data-changing query hides an outer name.
const CONTROLS: [Case; 3] = [
    Case {
        sql: "WITH s AS (SELECT nextval('q') AS n) INSERT INTO log VALUES (1)",
        returned: &[],
        held: HELD_AS_SET,
        src: SRC_AS_SET,
        log: &[&[1]],
        next: 1,
    },
    Case {
        sql: "WITH d AS (DELETE FROM src WHERE id = 1 RETURNING id), \
              u AS (WITH d AS (SELECT 2 AS id) UPDATE held SET v = (SELECT id FROM d) \
              WHERE id = 1 RETURNING v) SELECT * FROM u",
        returned: &[&[2]],
        held: &[&[1, 2], &[2, 20]],
        src: &[&[2, 200]],
        log: &[],
        next: 1,
    },
    Case {
        sql: "WITH d AS (DELETE FROM src WHERE id = 1 RETURNING id), \
              u AS (WITH d AS (SELECT 2 AS id) UPDATE held SET v = d.id + (SELECT id FROM d) \
              FROM d WHERE held.id = d.id RETURNING held.v) SELECT * FROM u",
        returned: &[&[4]],
        held: &[&[1, 10], &[2, 4]],
        src: &[&[2, 200]],
        log: &[],
        next: 1,
    },
];

/// The returned rows, `held`, `src`, `log` and the next number of the sequence.
type Outcome = Result<[Vec<Vec<Value>>; 5], String>;

fn ints(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().map(|value| Value::Int64(*value)).collect())
        .collect()
}

fn run(fixture: &SqlFixture, sql: &str) -> Outcome {
    let returned = fixture.execute(sql).map_err(|error| error.to_string())?;
    Ok([
        returned.rows().to_vec(),
        fixture.rows("SELECT id, v FROM held ORDER BY id"),
        fixture.rows("SELECT id, v FROM src ORDER BY id"),
        fixture.rows("SELECT id FROM log ORDER BY id"),
        fixture.rows("SELECT nextval('q')"),
    ])
}

fn outcomes(cases: &[Case]) -> Vec<(&'static str, Outcome)> {
    cases
        .iter()
        .map(|case| {
            let fixture = sql_fixture("with-run-once", &SETUP);
            (case.sql, run(&fixture, case.sql))
        })
        .collect()
}

fn expected(cases: &[Case]) -> Vec<(&'static str, Outcome)> {
    cases
        .iter()
        .map(|case| {
            let next: &[i64] = &[case.next];
            let outcome = [
                ints(case.returned),
                ints(case.held),
                ints(case.src),
                ints(case.log),
                ints(&[next]),
            ];
            (case.sql, Ok(outcome))
        })
        .collect()
}

#[test]
fn should_give_every_reader_of_a_volatile_with_query_the_same_rows() {
    // Arrange
    let expected = expected(&VOLATILE);

    // Act
    let actual = outcomes(&VOLATILE);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_run_a_chain_of_data_changing_with_queries() {
    // Arrange
    let expected = expected(&CHAINS);

    // Act
    let actual = outcomes(&CHAINS);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_keep_the_reads_of_unread_or_hidden_with_queries() {
    // Arrange
    let expected = expected(&CONTROLS);

    // Act
    let actual = outcomes(&CONTROLS);

    // Assert
    assert_eq!(actual, expected);
}
