//! An undeclared parameter compared with a calculation, or that is an operand of
//! date, time or interval arithmetic, takes its type (#2268). One that is used
//! again takes the type of its first use. The expected types and rows are those
//! of `PostgreSQL` 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const INT2: i32 = 21;
const INT4: i32 = 23;
const INT8: i32 = 20;
const FLOAT8: i32 = 701;
const NUMERIC: i32 = 1700;
const DATE: i32 = 1082;
const TIME: i32 = 1083;
const TIMESTAMP: i32 = 1114;
const TIMESTAMPTZ: i32 = 1184;
const INTERVAL: i32 = 1186;

/// A statement, its parameters, the described types and the rows as `a,b|c,d`.
type Case = (
    &'static str,
    &'static [&'static str],
    &'static [i32],
    &'static str,
);

type Outcome = (&'static str, Vec<i32>, String);

async fn seed(session: &mut WireSession) {
    for statement in [
        "CREATE TABLE h (id INT PRIMARY KEY, v INT, n NUMERIC, f FLOAT, d DATE, ts TIMESTAMP, \
         tz TIMESTAMPTZ, iv INTERVAL, b BIGINT, s SMALLINT, tm TIME)",
        "INSERT INTO h VALUES \
         (1, 1, 1, 1, '2026-01-02', '2026-01-02 00:00:00', '2026-01-02 00:00:00+00', '1 day', \
          1, 1, '01:00:00'), \
         (2, 2, 2.5, 2.5, '2026-03-04', '2026-03-04 05:00:00', '2026-03-04 05:00:00+00', '2 days', \
          5000000000, 2, '02:30:00'), \
         (3, -3, -3.5, -3.5, '2025-12-31', '2025-12-31 23:00:00', '2025-12-31 23:00:00+00', \
          '-1 day', -3, -3, '23:00:00')",
    ] {
        session.rows(statement).await;
    }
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

/// Runs one write and returns the `id` and `v` that the table then holds.
fn write(sql: &'static str, declared: &'static [i32], parameters: &'static [&str]) -> Outcome {
    with_wire_fixture(move |fixture| async move {
        let mut session = fixture.connect().await;
        seed(&mut session).await;
        let (described, _) = session.described_rows(sql, declared, parameters).await;
        let held = session.rows("SELECT id, v FROM h ORDER BY id").await;
        (sql, described, render(held))
    })
}

fn expected(cases: &[Case]) -> Vec<Outcome> {
    cases
        .iter()
        .map(|(sql, _, types, rows)| (*sql, types.to_vec(), (*rows).to_owned()))
        .collect()
}

const CALCULATIONS: [Case; 10] = [
    (
        "SELECT id FROM h WHERE v + 1 = $1 ORDER BY id",
        &["2"],
        &[INT4],
        "1",
    ),
    (
        "SELECT id FROM h WHERE v * 2 > $1 ORDER BY id",
        &["2"],
        &[INT4],
        "2",
    ),
    (
        "SELECT id FROM h WHERE -v < $1 ORDER BY id",
        &["0"],
        &[INT4],
        "1|2",
    ),
    (
        "SELECT id FROM h WHERE v % 2 = $1 ORDER BY id",
        &["0"],
        &[INT4],
        "2",
    ),
    (
        "SELECT id FROM h WHERE n * 2 = $1 ORDER BY id",
        &["5.0"],
        &[NUMERIC],
        "2",
    ),
    (
        "SELECT id FROM h WHERE f + n > $1 ORDER BY id",
        &["2"],
        &[FLOAT8],
        "2",
    ),
    (
        "SELECT id FROM h WHERE abs(v) = $1 ORDER BY id",
        &["3"],
        &[INT4],
        "3",
    ),
    (
        "SELECT id FROM h WHERE d + 1 = $1 ORDER BY id",
        &["2026-01-03"],
        &[DATE],
        "1",
    ),
    (
        "SELECT id FROM h WHERE v BETWEEN $1 AND $2 + 1 ORDER BY id",
        &["1", "1"],
        &[INT4, INT4],
        "1|2",
    ),
    (
        "SELECT id FROM h WHERE $1 = v + 1 ORDER BY id",
        &["3"],
        &[INT4],
        "2",
    ),
];

const RESULTS: [Case; 12] = [
    (
        "SELECT id FROM h WHERE $1 > abs(n) ORDER BY id",
        &["3"],
        &[NUMERIC],
        "1|2",
    ),
    (
        "SELECT id FROM h WHERE mod(v, 2) = $1 ORDER BY id",
        &["-1"],
        &[INT4],
        "3",
    ),
    (
        "SELECT id FROM h WHERE greatest(v, 0) = $1 ORDER BY id",
        &["0"],
        &[INT4],
        "3",
    ),
    (
        "SELECT id FROM h WHERE extract(year from d) = $1 ORDER BY id",
        &["2025"],
        &[NUMERIC],
        "3",
    ),
    (
        "SELECT id FROM h WHERE date_part('month', d) = $1 ORDER BY id",
        &["3"],
        &[FLOAT8],
        "2",
    ),
    (
        "SELECT id FROM h WHERE sqrt(abs(n)) > $1 ORDER BY id",
        &["1.5"],
        &[NUMERIC],
        "2|3",
    ),
    (
        "SELECT id FROM h WHERE $1 < (SELECT max(n) + 1 FROM h) ORDER BY id",
        &["3.2"],
        &[NUMERIC],
        "1|2|3",
    ),
    (
        "SELECT id FROM h WHERE -iv = $1 ORDER BY id",
        &["-1 day"],
        &[INTERVAL],
        "1",
    ),
    (
        "SELECT id FROM h WHERE abs(v) + 1 IN ($1, $2) ORDER BY id",
        &["2", "4"],
        &[INT4, INT4],
        "1|3",
    ),
    (
        "SELECT id FROM h WHERE date_trunc('day', ts) = $1 ORDER BY id",
        &["2026-03-04 00:00:00"],
        &[TIMESTAMP],
        "2",
    ),
    (
        "SELECT id FROM h WHERE CASE WHEN v > 0 THEN v ELSE 0 END = $1 ORDER BY id",
        &["0"],
        &[INT4],
        "3",
    ),
    (
        "SELECT id FROM h WHERE (v + 1) * $1 = 4 ORDER BY id",
        &["2"],
        &[INT4],
        "1",
    ),
];

const GROUPED: [Case; 3] = [
    (
        "SELECT v FROM h GROUP BY v HAVING count(*) = $1 ORDER BY v",
        &["1"],
        &[INT8],
        "-3|1|2",
    ),
    (
        "SELECT v FROM h GROUP BY v HAVING sum(v) * 2 > $1 ORDER BY v",
        &["2"],
        &[INT8],
        "2",
    ),
    (
        "SELECT a.id FROM h a JOIN h b ON a.id = b.id AND a.v * 2 = $1 ORDER BY a.id",
        &["2"],
        &[INT4],
        "1",
    ),
];

const TIMES: [Case; 6] = [
    (
        "SELECT id FROM h WHERE ts + $1 > $2 ORDER BY id",
        &["1 day", "2026-03-01 00:00:00"],
        &[INTERVAL, TIMESTAMP],
        "2",
    ),
    (
        "SELECT id FROM h WHERE $1 + ts > $2 ORDER BY id",
        &["1 day", "2026-03-01 00:00:00"],
        &[INTERVAL, TIMESTAMP],
        "2",
    ),
    (
        "SELECT id FROM h WHERE d - $1 > $2 ORDER BY id",
        &["2026-01-01", "30"],
        &[DATE, INT4],
        "2",
    ),
    (
        "SELECT id FROM h WHERE tz - $1 > $2 ORDER BY id",
        &["2026-01-01 00:00:00+00", "30 days"],
        &[TIMESTAMPTZ, INTERVAL],
        "2",
    ),
    (
        "SELECT id FROM h WHERE iv + $1 = iv ORDER BY id",
        &["00:00:00"],
        &[INTERVAL],
        "1|2|3",
    ),
    (
        "SELECT id FROM h WHERE iv * $1 > $2 ORDER BY id",
        &["2", "3 days"],
        &[FLOAT8, INTERVAL],
        "2",
    ),
];

const WRITES: [Case; 6] = [
    (
        "UPDATE h SET v = 100 WHERE v * 2 = $1",
        &["4"],
        &[INT4],
        "1,1|2,100|3,-3",
    ),
    (
        "DELETE FROM h WHERE f + n > $1",
        &["4"],
        &[FLOAT8],
        "1,1|3,-3",
    ),
    (
        "DELETE FROM h WHERE $1 = d + 1",
        &["2026-01-03"],
        &[DATE],
        "2,2|3,-3",
    ),
    (
        "MERGE INTO h USING (SELECT 1 AS k) q ON h.id = q.k AND abs(h.v) = $1 \
         WHEN MATCHED THEN DELETE",
        &["1"],
        &[INT4],
        "2,2|3,-3",
    ),
    (
        "INSERT INTO h (id, v) SELECT id + 10, v FROM h WHERE n * 2 > $1",
        &["4"],
        &[NUMERIC],
        "1,1|2,2|3,-3|12,2",
    ),
    (
        "DELETE FROM h WHERE ts - $1 > $2",
        &["2026-01-01 00:00:00", "10 days"],
        &[TIMESTAMP, INTERVAL],
        "1,1|3,-3",
    ),
];

/// `BETWEEN` compares with its first bound before it reads the second one.
const REUSED_BOUNDS: [Case; 10] = [
    (
        "SELECT id FROM h WHERE d BETWEEN $1 AND $1 + interval '7 days' ORDER BY id",
        &["2026-01-01"],
        &[DATE],
        "1",
    ),
    (
        "SELECT id FROM h WHERE b BETWEEN $1 AND $1 + abs(s) ORDER BY id",
        &["4999999999"],
        &[INT8],
        "2",
    ),
    (
        "SELECT id FROM h WHERE tm BETWEEN $1 AND $1 + interval '1 day' ORDER BY id",
        &["01:00:00"],
        &[TIME],
        "1",
    ),
    (
        "SELECT id FROM h WHERE s BETWEEN $1 AND $1 + 1 ORDER BY id",
        &["1"],
        &[INT2],
        "1|2",
    ),
    (
        "SELECT id FROM h WHERE ts NOT BETWEEN $1 AND $1 + interval '7 days' ORDER BY id",
        &["2026-01-01 00:00:00"],
        &[TIMESTAMP],
        "2|3",
    ),
    (
        "SELECT id FROM h WHERE tz BETWEEN SYMMETRIC $1 AND $1 - interval '7 days' ORDER BY id",
        &["2026-01-03 00:00:00+00"],
        &[TIMESTAMPTZ],
        "1|3",
    ),
    (
        "SELECT id FROM h WHERE $1 BETWEEN d AND $1 + interval '7 days' ORDER BY id",
        &["2026-01-02"],
        &[DATE],
        "1|3",
    ),
    (
        "SELECT id FROM h WHERE b BETWEEN $1 AND $1 + (SELECT max(s) FROM h) ORDER BY id",
        &["4999999999"],
        &[INT8],
        "2",
    ),
    (
        "SELECT v FROM h GROUP BY v HAVING max(d) BETWEEN $1 AND $1 + interval '7 days' ORDER BY v",
        &["2026-01-01"],
        &[DATE],
        "1",
    ),
    (
        "SELECT x.id FROM h x JOIN h y ON x.id = y.id AND y.b BETWEEN $1 AND $1 + y.s ORDER BY x.id",
        &["4999999999"],
        &[INT8],
        "2",
    ),
];

/// `CASE` compares its operand with each `WHEN` before it reads the next one.
const REUSED_BRANCHES: [Case; 3] = [
    (
        "SELECT id FROM h WHERE CASE d WHEN $1 THEN 1 WHEN $1 + interval '61 days' THEN 2 \
         ELSE 0 END > 0 ORDER BY id",
        &["2026-01-02"],
        &[DATE],
        "1|2",
    ),
    (
        "SELECT CASE b WHEN $1 THEN 'same' WHEN $1 + s THEN 'more' ELSE 'other' END FROM h \
         ORDER BY id",
        &["4999999998"],
        &[INT8],
        "other|more|other",
    ),
    (
        "SELECT CASE b WHEN $1 THEN abs(s) + $1 ELSE 0 END FROM h ORDER BY id",
        &["5000000000"],
        &[INT8],
        "0|5000000002|0",
    ),
];

/// A list types its calculations first, and separate conditions are read in order.
const REUSED_ELSEWHERE: [Case; 6] = [
    (
        "SELECT id FROM h WHERE d >= $1 AND d < $1 + interval '7 days' ORDER BY id",
        &["2026-01-01"],
        &[DATE],
        "1",
    ),
    (
        "SELECT id FROM h WHERE b = $1 OR b = $1 + abs(s) ORDER BY id",
        &["4999999998"],
        &[INT8],
        "2",
    ),
    (
        "SELECT id FROM h WHERE s IN ($1, $1 + s) ORDER BY id",
        &["1"],
        &[INT2],
        "1",
    ),
    (
        "SELECT id FROM h WHERE $1 + v = $1 * 2 ORDER BY id",
        &["2"],
        &[INT4],
        "2",
    ),
    (
        "SELECT id FROM h WHERE iv BETWEEN $1 - interval '1 day' AND $1 ORDER BY id",
        &["1 day"],
        &[INTERVAL],
        "1",
    ),
    (
        "SELECT id FROM h WHERE v BETWEEN $1 + 1 AND $1 * 2 ORDER BY id",
        &["1"],
        &[INT4],
        "2",
    ),
];

/// The calculation comes first and makes the parameter an interval, which a
/// `TIME` compares with as an interval.
const REUSED_BESIDE_TIME: [Case; 5] = [
    (
        "SELECT id FROM h WHERE tm BETWEEN $1 - interval '1 hour' AND $1 ORDER BY id",
        &["03:00:00"],
        &[INTERVAL],
        "2",
    ),
    (
        "SELECT id FROM h WHERE tm BETWEEN $1 - interval '2 hours' AND $1 ORDER BY id",
        &["1 day"],
        &[INTERVAL],
        "3",
    ),
    (
        "SELECT id FROM h WHERE tm NOT BETWEEN $1 - interval '1 hour' AND $1 ORDER BY id",
        &["03:00:00"],
        &[INTERVAL],
        "1|3",
    ),
    (
        "SELECT id FROM h WHERE tm IN ($1 - interval '90 minutes', $1) ORDER BY id",
        &["02:30:00"],
        &[INTERVAL],
        "1|2",
    ),
    (
        "SELECT CASE tm WHEN $1 - interval '90 minutes' THEN 'before' WHEN $1 THEN 'same' \
         ELSE 'other' END FROM h ORDER BY id",
        &["02:30:00"],
        &[INTERVAL],
        "before|same|other",
    ),
];

const REUSED_WRITES: [Case; 2] = [
    (
        "DELETE FROM h WHERE d BETWEEN $1 AND $1 + interval '7 days'",
        &["2026-01-01"],
        &[DATE],
        "2,2|3,-3",
    ),
    (
        "UPDATE h SET v = 100 WHERE b BETWEEN $1 AND $1 + abs(s)",
        &["4999999999"],
        &[INT8],
        "1,1|2,100|3,-3",
    ),
];

#[test]
fn should_type_a_parameter_compared_with_a_calculation() {
    // Arrange
    let cases: &'static [Case] = &CALCULATIONS;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_type_a_parameter_compared_with_the_result_of_a_function() {
    // Arrange
    let cases: &'static [Case] = &RESULTS;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_type_a_parameter_compared_with_a_calculation_of_a_group() {
    // Arrange
    let cases: &'static [Case] = &GROUPED;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_type_an_operand_of_date_arithmetic() {
    // Arrange
    let cases: &'static [Case] = &TIMES;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_type_a_parameter_compared_with_a_calculation_in_a_write() {
    // Arrange
    let cases: &'static [Case] = &WRITES;

    // Act
    let outcomes = cases
        .iter()
        .map(|&(sql, parameters, ..)| write(sql, &[], parameters))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_keep_a_declared_parameter_type_beside_a_calculation() {
    // Arrange
    let sql = "UPDATE h SET v = 100 WHERE n * 2 = $1";

    // Act
    let outcome = write(sql, &[FLOAT8], &["5"]);

    // Assert
    assert_eq!(outcome, (sql, vec![FLOAT8], "1,1|2,100|3,-3".to_owned()));
}

#[test]
fn should_keep_the_type_that_the_first_bound_gives_a_parameter() {
    // Arrange
    let cases: &'static [Case] = &REUSED_BOUNDS;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_keep_the_type_that_an_earlier_branch_gives_a_parameter() {
    // Arrange
    let cases: &'static [Case] = &REUSED_BRANCHES;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_type_a_parameter_used_again_in_a_list_or_another_condition() {
    // Arrange
    let cases: &'static [Case] = &REUSED_ELSEWHERE;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_compare_a_time_with_a_parameter_that_a_calculation_types() {
    // Arrange
    let cases: &'static [Case] = &REUSED_BESIDE_TIME;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_type_a_parameter_that_a_write_uses_again() {
    // Arrange
    let cases: &'static [Case] = &REUSED_WRITES;

    // Act
    let outcomes = cases
        .iter()
        .map(|&(sql, parameters, ..)| write(sql, &[], parameters))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(outcomes, expected(cases));
}
