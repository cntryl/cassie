//! A column written with its schema, as in `public.tw.k`, types an undeclared
//! parameter and names the target of a write (#2203). Types and rows are those
//! of `PostgreSQL` 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const INT8: i32 = 20;
const INT4: i32 = 23;
const TEXT: i32 = 25;

const SETUP: [&str; 9] = [
    "CREATE TABLE tw (k INT PRIMARY KEY, v INT)",
    "INSERT INTO tw VALUES (2, 20), (3, 30)",
    "CREATE SCHEMA s1",
    "CREATE TABLE s1.tw (k TEXT PRIMARY KEY, v INT)",
    "INSERT INTO s1.tw VALUES ('x', 1)",
    "CREATE TABLE \"Pub\" (\"K\" BIGINT PRIMARY KEY, v INT)",
    "INSERT INTO \"Pub\" VALUES (7, 70)",
    "CREATE TABLE b (k INT, w INT)",
    "INSERT INTO b VALUES (2, 200), (3, 300)",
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

const QUALIFIED: [Case; 7] = [
    (
        "SELECT v FROM tw WHERE public.tw.k = $1",
        &["2"],
        &[INT4],
        "20",
    ),
    (
        "SELECT v FROM tw WHERE postgres.public.tw.k = $1",
        &["2"],
        &[INT4],
        "20",
    ),
    (
        "SELECT public.tw.v FROM tw WHERE $1 = public.tw.k",
        &["2"],
        &[INT4],
        "20",
    ),
    (
        "SELECT v FROM tw WHERE public.tw.k BETWEEN $1 AND $2 ORDER BY v",
        &["2", "3"],
        &[INT4, INT4],
        "20|30",
    ),
    (
        "SELECT v FROM tw WHERE public.tw.k IN ($1, $2) ORDER BY v",
        &["2", "3"],
        &[INT4, INT4],
        "20|30",
    ),
    (
        "SELECT v FROM tw WHERE EXISTS (SELECT 1 FROM s1.tw WHERE public.tw.k = $1)",
        &["2"],
        &[INT4],
        "20",
    ),
    (
        "SELECT v FROM \"Pub\" WHERE public.\"Pub\".\"K\" = $1",
        &["7"],
        &[INT8],
        "70",
    ),
];

/// The schema of the reference is that of the `FROM` item.
const OTHER_SCHEMA: [Case; 1] = [(
    "SELECT v FROM s1.tw WHERE s1.tw.k = $1",
    &["x"],
    &[TEXT],
    "1",
)];

const TARGET: &str = "SELECT k, v FROM tw ORDER BY k";

/// A write, its parameter, the described type and what it left.
const WRITES: [(&str, &str, i32, &str, &str); 7] = [
    (
        "UPDATE tw SET v = public.tw.v + 1 WHERE public.tw.k = $1",
        "2",
        INT4,
        TARGET,
        "2,21|3,30",
    ),
    (
        "DELETE FROM tw WHERE public.tw.k = $1",
        "3",
        INT4,
        TARGET,
        "2,20",
    ),
    (
        "UPDATE tw SET v = b.w FROM b WHERE public.tw.k = b.k AND public.tw.k = $1",
        "2",
        INT4,
        TARGET,
        "2,200|3,30",
    ),
    (
        "DELETE FROM tw USING b WHERE public.tw.k = b.k AND b.k = $1",
        "3",
        INT4,
        TARGET,
        "2,20",
    ),
    (
        "UPDATE tw SET v = 0 WHERE EXISTS \
         (SELECT 1 FROM b WHERE public.tw.k = b.k AND b.k = $1)",
        "3",
        INT4,
        TARGET,
        "2,20|3,0",
    ),
    (
        "MERGE INTO tw USING b ON public.tw.k = b.k AND b.k = $1 \
         WHEN MATCHED THEN UPDATE SET v = public.tw.v + 5",
        "2",
        INT4,
        TARGET,
        "2,25|3,30",
    ),
    (
        "DELETE FROM \"Pub\" WHERE public.\"Pub\".\"K\" = $1",
        "7",
        INT8,
        "SELECT count(*) FROM \"Pub\"",
        "0",
    ),
];

#[test]
fn should_type_a_parameter_beside_a_schema_qualified_column() {
    // Arrange
    let cases = &QUALIFIED;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_type_a_parameter_beside_a_column_of_another_schema() {
    // Arrange
    let cases = &OTHER_SCHEMA;

    // Act
    let outcomes = read(cases);

    // Assert
    assert_eq!(outcomes, expected(cases));
}

#[test]
fn should_write_by_a_schema_qualified_column() {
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
fn should_refuse_a_schema_name_where_an_alias_hides_the_table() {
    // Arrange
    let statements = [
        "UPDATE tw AS t SET v = 1 WHERE public.tw.k = 2",
        "DELETE FROM tw AS t WHERE public.tw.k = 2",
    ];

    // Act
    let codes = with_wire_fixture(move |fixture| async move {
        let mut session = fixture.connect().await;
        seed(&mut session).await;
        let mut codes = Vec::new();
        for sql in statements {
            codes.push((sql, session.prepare_error(sql).await));
        }
        codes
    });

    // Assert
    assert_eq!(codes, statements.map(|sql| (sql, Some("42P01".to_owned()))));
}
