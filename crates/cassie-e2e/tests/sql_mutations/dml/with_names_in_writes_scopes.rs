//! The scope of `WITH` names at every depth of a write: a name is read from its
//! `WITH` query or the statement is refused with `0A000`, whether or not a table
//! has the name (#2130). The rows are those PostgreSQL 18.6 returns.

use cassie::types::Value;

use super::super::support_sql_fixture::{sql_fixture, SqlFixture};
use super::{ints, HELD};

const LOG: &str = "SELECT id, v FROM log ORDER BY id";

const SETUP: [&str; 7] = [
    "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE log (id INT PRIMARY KEY, v INT)",
    "CREATE SEQUENCE q",
    "INSERT INTO held VALUES (1, 10), (2, 20), (5, 50)",
    "INSERT INTO src VALUES (1, 100), (2, 200), (3, 300)",
    "INSERT INTO log VALUES (2, 1002)",
];

/// Tables with the names of the `WITH` queries below, whose negative values show
/// a wrong read.
const SHADOWS: [&str; 6] = [
    "CREATE TABLE s (id INT PRIMARY KEY, v INT)",
    "INSERT INTO s VALUES (1, -1), (2, -2), (3, -3)",
    "CREATE TABLE t (id INT PRIMARY KEY, v INT)",
    "INSERT INTO t VALUES (1, -1), (2, -2), (3, -3)",
    "CREATE TABLE a (id INT PRIMARY KEY, v INT)",
    "INSERT INTO a VALUES (1, -1), (2, -2), (3, -3)",
];

macro_rules! outer {
    () => {
        "WITH s AS (SELECT id, v FROM src) "
    };
}

/// An inner query of the same name that reads the outer one.
macro_rules! same_name {
    () => {
        "(WITH s AS (SELECT * FROM s) SELECT max(v) FROM s)"
    };
}

macro_rules! merge {
    () => {
        "MERGE INTO held USING src ON src.id = held.id "
    };
}

/// Statements whose inner `WITH` list hides a name that it reads.
const HIDDEN_BY_AN_INNER_LIST: [&str; 15] = [
    concat!(
        outer!(),
        "UPDATE held SET v = ",
        same_name!(),
        " WHERE id = 1 RETURNING v"
    ),
    concat!(
        outer!(),
        "DELETE FROM held WHERE id = 1 AND ",
        same_name!(),
        " < 0"
    ),
    concat!(outer!(), "INSERT INTO log VALUES (7, ", same_name!(), ")"),
    concat!(
        outer!(),
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET v = ",
        same_name!()
    ),
    concat!(
        outer!(),
        "INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE SET v = 5 WHERE ",
        same_name!(),
        " < 0"
    ),
    concat!(
        outer!(),
        "UPDATE held SET (v) = ",
        same_name!(),
        " WHERE id = 1"
    ),
    concat!(
        outer!(),
        "UPDATE held SET v = 5 WHERE ",
        same_name!(),
        " < 0"
    ),
    concat!(
        outer!(),
        "INSERT INTO log VALUES (8, 1) RETURNING ",
        same_name!()
    ),
    concat!(
        outer!(),
        merge!(),
        "AND ",
        same_name!(),
        " < 0 WHEN MATCHED THEN UPDATE SET v = 0"
    ),
    concat!(
        outer!(),
        merge!(),
        "WHEN MATCHED AND ",
        same_name!(),
        " < 0 THEN DELETE"
    ),
    concat!(
        outer!(),
        merge!(),
        "WHEN MATCHED THEN UPDATE SET v = ",
        same_name!()
    ),
    concat!(
        outer!(),
        merge!(),
        "WHEN NOT MATCHED THEN INSERT VALUES (src.id, ",
        same_name!(),
        ")"
    ),
    "WITH s AS (SELECT id, v FROM src), u AS (UPDATE held SET v = \
     (WITH s AS (SELECT * FROM s) SELECT max(v) FROM s) WHERE id = 1 RETURNING v) \
     SELECT * FROM u",
    // The inner `a` hides what `s` reads.
    "WITH a AS (SELECT id, v FROM src), s AS (SELECT id, v FROM a) \
     UPDATE held SET v = (WITH a AS (SELECT 5 AS id, 7 AS v) SELECT max(v) FROM s) WHERE id = 1",
    concat!(
        outer!(),
        "UPDATE held SET v = (WITH i AS (SELECT * FROM s), s AS (SELECT * FROM i) \
         SELECT max(v) FROM s) WHERE id = 1"
    ),
];

/// Volatile queries read in places that may run once for each row, with the
/// `held` rows that PostgreSQL leaves and the next number of the sequence.
type RunOnce = (&'static str, &'static [&'static [i64]], i64);

const READ_PER_ROW: [RunOnce; 5] = [
    (
        "WITH s AS (SELECT nextval('q') AS n) INSERT INTO held VALUES (1, 0), (2, 0), (5, 0) \
         ON CONFLICT (id) DO UPDATE SET v = (SELECT n FROM s)",
        &[&[1, 1], &[2, 1], &[5, 1]],
        2,
    ),
    (
        concat!(
            "WITH s AS (SELECT id AS k, nextval('q') AS n FROM src) ",
            merge!(),
            "WHEN MATCHED THEN UPDATE SET v = (SELECT n FROM s WHERE k = held.id)"
        ),
        &[&[1, 1], &[2, 2], &[5, 50]],
        4,
    ),
    (
        "WITH s AS (SELECT id AS k, nextval('q') AS n FROM src), \
         u AS (UPDATE held SET v = (SELECT n FROM s WHERE k = held.id) WHERE id < 3 RETURNING id) \
         SELECT * FROM u",
        &[&[1, 1], &[2, 2], &[5, 50]],
        4,
    ),
    (
        concat!(
            "WITH s AS (SELECT nextval('q') AS n) MERGE INTO held USING src ON src.id = held.id ",
            "AND held.id > (SELECT n FROM s) WHEN MATCHED THEN UPDATE SET v = 0"
        ),
        &[&[1, 10], &[2, 0], &[5, 50]],
        2,
    ),
    (
        "WITH s AS (SELECT nextval('q') AS n) UPDATE held SET v = (SELECT n FROM s)",
        &[&[1, 1], &[2, 1], &[5, 1]],
        2,
    ),
];

/// A statement, the rows it returns, a query over its effect and those rows.
type Read = (
    &'static str,
    &'static [&'static [i64]],
    &'static str,
    &'static [&'static [i64]],
);

macro_rules! doubled {
    () => {
        "WITH t AS (SELECT id, (SELECT max(9 * id) FROM held x WHERE x.id = held.id) AS v \
         FROM held) "
    };
}

macro_rules! deleted {
    () => {
        "WITH d AS (DELETE FROM held WHERE id = 1 RETURNING id, v) "
    };
}

const SCOPED_READS: [Read; 30] = [
    // A later name under `RECURSIVE` in an inner list.
    (
        concat!(
            outer!(),
            "UPDATE held SET v = (WITH RECURSIVE x AS (SELECT max(v) AS v FROM t), ",
            "t AS (SELECT 5 AS v) SELECT v FROM x) WHERE id = 1"
        ),
        &[],
        HELD,
        &[&[1, 5], &[2, 20], &[5, 50]],
    ),
    // Inner lists that read nothing they hide.
    (
        concat!(
            outer!(),
            "UPDATE held SET v = (WITH s AS (SELECT 5 AS v) SELECT max(v) FROM s) WHERE id = 1"
        ),
        &[],
        HELD,
        &[&[1, 5], &[2, 20], &[5, 50]],
    ),
    (
        concat!(
            outer!(),
            "UPDATE held SET v = (WITH i AS (SELECT * FROM s) SELECT max(v) FROM i) WHERE id = 1"
        ),
        &[],
        HELD,
        &[&[1, 300], &[2, 20], &[5, 50]],
    ),
    (
        concat!(
            outer!(),
            "UPDATE held SET v = (SELECT max(v) FROM ",
            "(WITH s AS (SELECT * FROM s) SELECT * FROM s) y) WHERE id = 1"
        ),
        &[],
        HELD,
        &[&[1, 300], &[2, 20], &[5, 50]],
    ),
    (
        concat!(
            outer!(),
            "INSERT INTO log SELECT id + 10, v FROM ",
            "(WITH s AS (SELECT * FROM s WHERE v > 100) SELECT * FROM s) y"
        ),
        &[],
        LOG,
        &[&[2, 1002], &[12, 200], &[13, 300]],
    ),
    // A body's own list reaches its `ON CONFLICT` and `MERGE` clauses.
    (
        "WITH u AS (WITH s AS (SELECT id, v FROM src) INSERT INTO held VALUES (1, 0) \
         ON CONFLICT (id) DO UPDATE SET v = (SELECT max(v) FROM s) RETURNING id, v) \
         SELECT id, v FROM u",
        &[&[1, 300]],
        HELD,
        &[&[1, 300], &[2, 20], &[5, 50]],
    ),
    (
        "WITH u AS (WITH s AS (SELECT id, v FROM src) INSERT INTO held VALUES (1, 0) \
         ON CONFLICT (id) DO UPDATE SET v = 5 WHERE EXISTS (SELECT 1 FROM s WHERE s.v = 300) \
         RETURNING id, v) SELECT id, v FROM u",
        &[&[1, 5]],
        HELD,
        &[&[1, 5], &[2, 20], &[5, 50]],
    ),
    (
        concat!(
            "WITH u AS (WITH s AS (SELECT id, v FROM src) ",
            merge!(),
            "WHEN MATCHED THEN UPDATE SET v = (SELECT max(s.v) FROM s) ",
            "RETURNING held.id, held.v) SELECT id, v FROM u ORDER BY id"
        ),
        &[&[1, 300], &[2, 300]],
        HELD,
        &[&[1, 300], &[2, 300], &[5, 50]],
    ),
    // The body's own query wins over an outer one of the same name.
    (
        "WITH s AS (SELECT 1 AS id, 7 AS v), u AS (WITH s AS (SELECT id, v FROM src) \
         INSERT INTO held VALUES (1, 0) ON CONFLICT (id) DO UPDATE \
         SET v = (SELECT max(v) FROM s) RETURNING id, v) SELECT id, v FROM u",
        &[&[1, 300]],
        HELD,
        &[&[1, 300], &[2, 20], &[5, 50]],
    ),
    (
        "WITH u AS (WITH s AS (SELECT id, v FROM src) UPDATE held SET v = s.v FROM s \
         WHERE s.id = held.id RETURNING s.v) SELECT v + 1 FROM u ORDER BY 1",
        &[&[101], &[201]],
        HELD,
        &[&[1, 100], &[2, 200], &[5, 50]],
    ),
    // A volatile query in a place that runs once.
    (
        "WITH s AS (SELECT nextval('q') AS n) INSERT INTO log SELECT id + 10, n FROM held, s",
        &[],
        LOG,
        &[&[2, 1002], &[11, 1], &[12, 1], &[15, 1]],
    ),
    (
        "WITH s AS (SELECT nextval('q') AS n) UPDATE held SET v = s.n FROM s",
        &[],
        HELD,
        &[&[1, 1], &[2, 1], &[5, 1]],
    ),
    (
        "WITH s AS (SELECT nextval('q') AS n) INSERT INTO log VALUES (9, (SELECT n FROM s))",
        &[],
        LOG,
        &[&[2, 1002], &[9, 1]],
    ),
    // The source query of an `INSERT` receives the prepared bodies.
    (
        "WITH t AS (SELECT id, v FROM src), \
         u AS (INSERT INTO held SELECT id + 20, v FROM t RETURNING id, v) \
         INSERT INTO log SELECT id + 20, v FROM u",
        &[],
        LOG,
        &[&[2, 1002], &[41, 100], &[42, 200], &[43, 300]],
    ),
    (
        "WITH t AS (SELECT id, v FROM src), \
         u AS (UPDATE held SET v = t.v FROM t WHERE t.id = held.id RETURNING held.id, held.v) \
         INSERT INTO log SELECT id + 20, v FROM u",
        &[],
        LOG,
        &[&[2, 1002], &[21, 100], &[22, 200]],
    ),
    (
        "WITH t AS (SELECT id, v FROM src), \
         u AS (DELETE FROM held WHERE id IN (SELECT id FROM t) RETURNING id, v) \
         INSERT INTO log SELECT id + 20, v FROM u",
        &[],
        LOG,
        &[&[2, 1002], &[21, 10], &[22, 20]],
    ),
    (
        "WITH t AS (SELECT id, v FROM src), \
         u AS (INSERT INTO held SELECT id + 20, v FROM t RETURNING id, v) \
         INSERT INTO log SELECT id + 30, v FROM t",
        &[],
        LOG,
        &[&[2, 1002], &[31, 100], &[32, 200], &[33, 300]],
    ),
    // A column of a `WITH` query is not the target's or the source's.
    (
        concat!(
            "WITH t AS (SELECT id, v FROM src) ",
            merge!(),
            "WHEN MATCHED THEN UPDATE SET v = (SELECT v FROM t WHERE id = 3)"
        ),
        &[],
        HELD,
        &[&[1, 300], &[2, 300], &[5, 50]],
    ),
    (
        "WITH t AS (SELECT id, v FROM src) UPDATE held \
         SET v = (SELECT v FROM t WHERE id = 3) FROM src WHERE src.id = held.id",
        &[],
        HELD,
        &[&[1, 300], &[2, 300], &[5, 50]],
    ),
    (
        concat!(
            "WITH t AS (SELECT id, v FROM src) ",
            merge!(),
            "WHEN MATCHED AND (SELECT v FROM t WHERE id = 3) = 300 THEN DELETE"
        ),
        &[],
        HELD,
        &[&[5, 50]],
    ),
    (
        concat!(
            outer!(),
            "DELETE FROM held USING s WHERE s.id = held.id ",
            "AND held.id = (SELECT min(id) FROM s) RETURNING (SELECT max(v) FROM s)"
        ),
        &[&[300]],
        HELD,
        &[&[2, 20], &[5, 50]],
    ),
    // A column that is itself a scalar subquery keeps its type.
    (
        concat!(
            doubled!(),
            "INSERT INTO log VALUES (2, 2) ON CONFLICT (id) DO UPDATE \
             SET v = (SELECT count(*) FROM t WHERE v > '5')"
        ),
        &[],
        LOG,
        &[&[2, 3]],
    ),
    (
        concat!(
            doubled!(),
            "INSERT INTO log VALUES (2, 2) ON CONFLICT (id) DO UPDATE \
             SET v = (SELECT sum(v) FROM t)"
        ),
        &[],
        LOG,
        &[&[2, 72]],
    ),
    (
        concat!(
            doubled!(),
            "INSERT INTO log VALUES (2, 2) ON CONFLICT (id) DO UPDATE \
             SET v = 0 WHERE (SELECT sum(v) FROM t) = 72"
        ),
        &[],
        LOG,
        &[&[2, 0]],
    ),
    (
        concat!(
            doubled!(),
            "MERGE INTO log USING (SELECT 2 AS id) y ON y.id = log.id WHEN MATCHED \
             THEN UPDATE SET v = (SELECT count(*) FROM t WHERE v > '5')"
        ),
        &[],
        LOG,
        &[&[2, 3]],
    ),
    // An inner query with the name of a data-modifying one keeps its own rows.
    (
        concat!(
            deleted!(),
            "UPDATE held SET v = (WITH d AS (SELECT 7 AS a) SELECT a FROM d) WHERE id = 2"
        ),
        &[],
        HELD,
        &[&[2, 7], &[5, 50]],
    ),
    (
        concat!(
            deleted!(),
            "INSERT INTO log VALUES ((WITH d AS (SELECT 5 AS a) SELECT a FROM d), 1)"
        ),
        &[],
        LOG,
        &[&[2, 1002], &[5, 1]],
    ),
    (
        concat!(
            deleted!(),
            "DELETE FROM held WHERE id IN (WITH d AS (SELECT 2 AS a) SELECT a FROM d)"
        ),
        &[],
        HELD,
        &[&[5, 50]],
    ),
    (
        concat!(
            outer!(),
            "UPDATE held SET v = (SELECT max(v) FROM s) WHERE id = 1 ",
            "RETURNING (SELECT min(v) FROM s)"
        ),
        &[&[100]],
        HELD,
        &[&[1, 300], &[2, 20], &[5, 50]],
    ),
    (
        concat!(
            outer!(),
            merge!(),
            "WHEN MATCHED THEN UPDATE SET v = (SELECT max(y.v) FROM ",
            "(WITH s AS (SELECT * FROM s) SELECT * FROM s) y)"
        ),
        &[],
        HELD,
        &[&[1, 300], &[2, 300], &[5, 50]],
    ),
];

type Rows = Vec<Vec<Value>>;

/// `held`, `log` and the next number of the sequence.
type State = (Rows, Rows, Rows);

fn fixture(shadowed: bool) -> SqlFixture {
    let shadows: &[&str] = if shadowed { &SHADOWS } else { &[] };
    sql_fixture("with-names-scopes", &[&SETUP[..], shadows].concat())
}

fn state(fixture: &SqlFixture) -> State {
    (
        fixture.rows(HELD),
        fixture.rows(LOG),
        fixture.rows("SELECT nextval('q')"),
    )
}

fn untouched() -> State {
    (
        ints(&[&[1, 10], &[2, 20], &[5, 50]]),
        ints(&[&[2, 1002]]),
        ints(&[&[1]]),
    )
}

/// Runs each statement with and without the shadow tables, and reports its
/// SQLSTATE and what it left.
fn refusals(statements: &[&'static str]) -> Vec<(&'static str, bool, &'static str, State)> {
    statements
        .iter()
        .flat_map(|sql| {
            [false, true].map(|shadowed| {
                let fixture = fixture(shadowed);
                let code = fixture
                    .execute(sql)
                    .map_or_else(|error| error.sql_state(), |_| "00000");
                (*sql, shadowed, code, state(&fixture))
            })
        })
        .collect()
}

fn refused_with(
    statements: &[&'static str],
    code: &'static str,
) -> Vec<(&'static str, bool, &'static str, State)> {
    statements
        .iter()
        .flat_map(|sql| [false, true].map(|shadowed| (*sql, shadowed, code, untouched())))
        .collect()
}

#[test]
fn should_refuse_a_write_whose_inner_list_hides_a_name_it_reads() {
    // Arrange
    let expected = refused_with(&HIDDEN_BY_AN_INNER_LIST, "0A000");

    // Act
    let actual = refusals(&HIDDEN_BY_AN_INNER_LIST);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_run_a_volatile_query_once_that_is_read_for_each_row() {
    // Arrange
    let expected = READ_PER_ROW
        .map(|(sql, held, next)| {
            let next: &[i64] = &[next];
            (sql, Ok::<_, String>((ints(held), ints(&[next]))))
        })
        .to_vec();

    // Act
    let actual = READ_PER_ROW
        .map(|(sql, _, _)| {
            let fixture = fixture(false);
            let outcome = fixture
                .execute(sql)
                .map(|_| (fixture.rows(HELD), fixture.rows("SELECT nextval('q')")))
                .map_err(|error| error.to_string());
            (sql, outcome)
        })
        .to_vec();

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_run_a_volatile_function_once_beside_a_stable_one_of_its_name() {
    // Arrange
    let mut fixture = sql_fixture("with-names-volatile-twin", &[]);
    fixture.cassie.startup().expect("start Cassie");
    fixture.session = fixture.cassie.create_session("tester", None);
    for sql in SETUP.iter().chain(&[
        "CREATE FUNCTION once2() RETURNS BIGINT VOLATILE AS 'nextval(''q'')'",
        "CREATE SCHEMA other",
        "CREATE FUNCTION other.once2() RETURNS BIGINT IMMUTABLE AS '5'",
    ]) {
        fixture.execute(sql).expect("setup");
    }

    // Act
    let actual = fixture
        .execute(
            "WITH x AS (SELECT once2() AS n) INSERT INTO held VALUES (1, 0), (2, 0), (5, 0) \
             ON CONFLICT (id) DO UPDATE SET v = (SELECT n FROM x)",
        )
        .map(|_| (fixture.rows(HELD), fixture.rows("SELECT nextval('q')")))
        .map_err(|error| error.to_string());

    // Assert
    let expected = (ints(&[&[1, 1], &[2, 1], &[5, 1]]), ints(&[&[2]]));
    assert_eq!(actual, Ok(expected));
}

#[test]
fn should_reject_a_bare_column_that_no_with_query_in_scope_declares() {
    // Arrange
    let statements = [concat!(
        "WITH s AS (SELECT id, v AS w FROM src) ",
        merge!(),
        "WHEN MATCHED THEN UPDATE SET v = (SELECT max(v) FROM s)"
    )];
    let expected = refused_with(&statements, "42702");

    // Act
    let actual = refusals(&statements);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_read_the_with_query_at_every_depth_of_a_write() {
    // Arrange
    let expected: Vec<_> = SCOPED_READS
        .iter()
        .flat_map(|(sql, returns, _, leaves)| {
            [false, true].map(|shadowed| {
                let rows = (ints(returns), ints(leaves));
                (*sql, shadowed, Ok::<_, String>(rows))
            })
        })
        .collect();

    // Act
    let actual: Vec<_> = SCOPED_READS
        .iter()
        .flat_map(|(sql, _, check, _)| {
            [false, true].map(|shadowed| {
                let fixture = fixture(shadowed);
                let outcome = fixture
                    .execute(sql)
                    .map(|result| (result.rows().to_vec(), fixture.rows(check)))
                    .map_err(|error| error.to_string());
                (*sql, shadowed, outcome)
            })
        })
        .collect();

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_type_the_returned_columns_of_a_body_from_its_with_query() {
    // Arrange
    let fixture = fixture(false);
    fixture
        .execute("CREATE TABLE s (id INT PRIMARY KEY, v TEXT)")
        .expect("a table of the name with another type");
    let sql = "WITH u AS (WITH s AS (SELECT id, v FROM src) UPDATE held SET v = s.v FROM s \
               WHERE s.id = held.id RETURNING s.v) SELECT v + 1 FROM u ORDER BY 1";

    // Act
    let actual = fixture
        .execute(sql)
        .map(|result| result.rows().to_vec())
        .map_err(|error| error.to_string());

    // Assert
    assert_eq!(actual, Ok(ints(&[&[101], &[201]])));
}
