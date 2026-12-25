//! An undeclared parameter beside a column of an enclosing query, or beside a
//! renamed column of a `p.*` list, takes that column's type (#2149). Types and
//! rows are those of `PostgreSQL` 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const INT8: i32 = 20;
const INT4: i32 = 23;
const TEXT: i32 = 25;
const NUMERIC: i32 = 1700;

const SETUP: [&str; 10] = [
    "CREATE TABLE a (k INT PRIMARY KEY, u BIGINT)",
    "CREATE TABLE b (k INT PRIMARY KEY, c INT)",
    "INSERT INTO a VALUES (1, 2), (2, 3)",
    "INSERT INTO b VALUES (2, 3), (3, 4)",
    "CREATE TABLE t1 (k INT, v TEXT)",
    "CREATE TABLE t2 (k TEXT, v INT)",
    "INSERT INTO t1 VALUES (1, 'x')",
    "INSERT INTO t2 VALUES ('y', 5)",
    "CREATE TYPE mood AS ENUM ('sad', 'ok')",
    "CREATE TABLE m (id INT PRIMARY KEY, m mood, c VARCHAR(5), n NUMERIC(6,2))",
];

/// A statement, its parameters, the described types and the rows as `a,b|c,d`.
type Case = (
    &'static str,
    &'static [&'static str],
    &'static [i32],
    &'static str,
);

type Outcome = (&'static str, Vec<i32>, String);

async fn seed(session: &mut WireSession) {
    for statement in SETUP {
        session.rows(statement).await;
    }
    session
        .rows("INSERT INTO m VALUES (1, 'ok', 'ab', 1.5)")
        .await;
}

fn render(rows: Rows) -> String {
    rows.into_iter()
        .map(|row| {
            let cells = row.into_iter().map(Option::unwrap_or_default);
            cells.collect::<Vec<_>>().join(",")
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// Runs each statement on the same rows, with no declared parameter type.
fn read(cases: &'static [Case]) -> Vec<Outcome> {
    with_wire_fixture(move |fixture| async move {
        let mut session = fixture.connect().await;
        seed(&mut session).await;
        let mut outcomes = Vec::new();
        for (sql, parameters, ..) in cases {
            let (described, rows) = session.described_rows(sql, &[], parameters).await;
            outcomes.push((*sql, described, render(rows)));
        }
        outcomes
    })
}

fn expected(cases: &[Case]) -> Vec<Outcome> {
    cases
        .iter()
        .map(|(sql, _, types, rows)| (*sql, types.to_vec(), (*rows).to_owned()))
        .collect()
}

const QUERIES: [Case; 11] = [
    (
        "SELECT a.u FROM a WHERE EXISTS (SELECT 1 FROM b WHERE b.k > $1 AND a.k > $2) \
         ORDER BY a.u",
        &["0", "0"],
        &[INT4, INT4],
        "2|3",
    ),
    (
        "SELECT k FROM a WHERE EXISTS (SELECT 1 FROM b WHERE a.u = $1)",
        &["2"],
        &[INT8],
        "1",
    ),
    (
        "SELECT k FROM a WHERE k IN (SELECT b.k FROM b WHERE a.u > $1)",
        &["0"],
        &[INT8],
        "2",
    ),
    (
        "SELECT k FROM a WHERE u = (SELECT min(b.k) FROM b WHERE a.k = $1)",
        &["1"],
        &[INT4],
        "1",
    ),
    (
        "SELECT k FROM a WHERE EXISTS (SELECT 1 FROM b WHERE EXISTS \
         (SELECT 1 FROM b c2 WHERE a.u > $1 AND c2.k = b.k AND b.c > $2)) ORDER BY k",
        &["0", "0"],
        &[INT8, INT4],
        "1|2",
    ),
    (
        "SELECT (SELECT max(b.k) FROM b WHERE a.u = $1) FROM a ORDER BY 1",
        &["2"],
        &[INT8],
        "3|",
    ),
    (
        "SELECT x.k FROM a x WHERE EXISTS (SELECT 1 FROM b WHERE x.u = $1)",
        &["2"],
        &[INT8],
        "1",
    ),
    (
        "WITH w AS (SELECT * FROM a) SELECT k FROM w \
         WHERE EXISTS (SELECT 1 FROM b WHERE w.u = $1)",
        &["2"],
        &[INT8],
        "1",
    ),
    (
        "SELECT k FROM (SELECT * FROM a) d WHERE EXISTS (SELECT 1 FROM b WHERE d.u = $1)",
        &["2"],
        &[INT8],
        "1",
    ),
    (
        "SELECT a.k, l.c FROM a, LATERAL (SELECT b.c FROM b WHERE a.u = $1) l ORDER BY 1, 2",
        &["2"],
        &[INT8],
        "1,3|1,4",
    ),
    (
        "SELECT k FROM a WHERE EXISTS (SELECT 1 FROM b WHERE u = $1)",
        &["2"],
        &[INT8],
        "1",
    ),
];

const RENAMED: [Case; 6] = [
    (
        "SELECT * FROM (SELECT p.*, q.* FROM a p, b q WHERE q.k = p.u) d(x, y, z, w) \
         WHERE w = $1",
        &["3"],
        &[INT4],
        "1,2,2,3",
    ),
    (
        "WITH s AS (SELECT p.*, q.* FROM a p, b q WHERE q.k = p.u) \
         SELECT * FROM s d(x, y, z, w) WHERE w = $1",
        &["3"],
        &[INT4],
        "1,2,2,3",
    ),
    (
        "SELECT x, w FROM (SELECT p.*, 1 AS one, q.* FROM a p, b q) d(x, y, o, z, w) \
         WHERE w = $1 AND o = $2 ORDER BY x",
        &["3", "1"],
        &[INT4, INT4],
        "1,3|2,3",
    ),
    (
        "SELECT y FROM (SELECT p.* FROM a p) d(x, y) WHERE y = $1",
        &["3"],
        &[INT8],
        "3",
    ),
    (
        "WITH s AS (SELECT p.* FROM a p) SELECT y FROM s d(x, y) WHERE y = $1",
        &["3"],
        &[INT8],
        "3",
    ),
    (
        "SELECT w FROM (SELECT b.*, a.* FROM b, a) d(z, w, x, y) WHERE y = $1 ORDER BY w",
        &["3"],
        &[INT8],
        "3|4",
    ),
];

/// An outer column beside an inner one of its name but of another type.
const INNER_NAMES: [Case; 2] = [
    (
        "SELECT t1.k FROM t1 WHERE EXISTS (SELECT 1 FROM t2 WHERE k = $1)",
        &["y"],
        &[TEXT],
        "1",
    ),
    (
        "SELECT t1.k FROM t1 WHERE EXISTS (SELECT 1 FROM t2 WHERE v = $1)",
        &["5"],
        &[INT4],
        "1",
    ),
];

const OUTER_NAMES: [Case; 4] = [
    (
        "SELECT id FROM m WHERE EXISTS (SELECT 1 FROM t2 WHERE m.id = $1)",
        &["1"],
        &[INT4],
        "1",
    ),
    (
        "SELECT t1.k FROM t1 WHERE EXISTS (SELECT 1 FROM t2 WHERE t1.k = $1)",
        &["1"],
        &[INT4],
        "1",
    ),
    (
        "SELECT id FROM m WHERE EXISTS (SELECT 1 FROM t2 WHERE m.c = $1)",
        &["ab"],
        &[TEXT],
        "1",
    ),
    (
        "SELECT id FROM m WHERE EXISTS (SELECT 1 FROM t2 WHERE m.n = $1)",
        &["1.5"],
        &[NUMERIC],
        "1",
    ),
];

/// A write, its parameter, the described type and a query of what it left.
const WRITES: [(&str, &str, i32, &str, &str); 4] = [
    (
        "UPDATE a SET u = (SELECT count(*) + 5 FROM b WHERE a.u = $1) WHERE k = 1",
        "2",
        INT8,
        "SELECT k, u FROM a ORDER BY k",
        "1,7|2,3",
    ),
    (
        "DELETE FROM a WHERE EXISTS (SELECT 1 FROM b WHERE a.u = $1 AND b.k = 2)",
        "2",
        INT8,
        "SELECT k, u FROM a ORDER BY k",
        "2,3",
    ),
    (
        "UPDATE t1 SET v = 'z' WHERE EXISTS (SELECT 1 FROM t2 WHERE t1.k = $1)",
        "1",
        INT4,
        "SELECT v FROM t1",
        "z",
    ),
    (
        "DELETE FROM t1 WHERE EXISTS (SELECT 1 FROM t2 WHERE t1.v = $1)",
        "x",
        TEXT,
        "SELECT count(*) FROM t1",
        "0",
    ),
];

#[test]
fn should_type_a_parameter_beside_an_outer_column_in_a_query() {
    // Arrange
    let cases = &QUERIES;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_type_a_parameter_beside_an_outer_column_of_a_shared_name() {
    // Arrange
    let cases = &OUTER_NAMES;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_let_an_inner_column_hide_an_outer_one() {
    // Arrange
    let cases = &INNER_NAMES;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_type_a_parameter_beside_a_renamed_column_of_a_qualified_star() {
    // Arrange
    let cases = &RENAMED;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_type_a_parameter_beside_an_outer_column_in_a_write() {
    // Arrange
    let writes = WRITES;

    // Act
    let outcomes = writes.map(|(sql, parameter, _, check, _)| {
        with_wire_fixture(move |fixture| async move {
            let mut session = fixture.connect().await;
            seed(&mut session).await;
            let (described, _) = session.described_rows(sql, &[], &[parameter]).await;
            (sql, described, render(session.rows(check).await))
        })
    });

    // Assert
    let expected =
        writes.map(|(sql, _, data_type, _, left)| (sql, vec![data_type], left.to_owned()));
    assert_eq!(outcomes, expected);
}

#[test]
fn should_type_a_parameter_beside_an_outer_enum_column() {
    // Arrange
    let local = "SELECT id FROM m WHERE m = $1";
    let outer = "SELECT id FROM m WHERE EXISTS (SELECT 1 FROM t2 WHERE m.m = $1)";

    // Act
    let (local, outer) = with_wire_fixture(move |fixture| async move {
        let mut session = fixture.connect().await;
        seed(&mut session).await;
        let local = session.described_rows(local, &[], &["ok"]).await;
        let outer = session.described_rows(outer, &[], &["ok"]).await;
        ((local.0, render(local.1)), (outer.0, render(outer.1)))
    });

    // Assert
    assert_eq!(outer, local);
}
