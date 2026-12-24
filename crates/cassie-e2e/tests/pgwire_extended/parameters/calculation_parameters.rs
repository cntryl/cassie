//! An undeclared parameter compared with a calculation, or that is an operand of
//! date, time or interval arithmetic, takes its type (#2268). The expected types
//! and rows are those of `PostgreSQL` 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const INT4: i32 = 23;
const INT8: i32 = 20;
const FLOAT8: i32 = 701;
const NUMERIC: i32 = 1700;
const DATE: i32 = 1082;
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
         tz TIMESTAMPTZ, iv INTERVAL)",
        "INSERT INTO h VALUES \
         (1, 1, 1, 1, '2026-01-02', '2026-01-02 00:00:00', '2026-01-02 00:00:00+00', '1 day'), \
         (2, 2, 2.5, 2.5, '2026-03-04', '2026-03-04 05:00:00', '2026-03-04 05:00:00+00', '2 days'), \
         (3, -3, -3.5, -3.5, '2025-12-31', '2025-12-31 23:00:00', '2025-12-31 23:00:00+00', \
          '-1 day')",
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
