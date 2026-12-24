//! Undeclared parameters of `string_agg`, and beside a catalog column that is
//! read through a derived table or a `WITH` query (#2152). The expected types
//! and rows are those of PostgreSQL 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows};

const TEXT: i32 = 25;
const NAME: i32 = 19;
const BYTEA: i32 = 17;
const INT4: i32 = 23;

type Case = (
    &'static str,
    &'static [&'static str],
    &'static [i32],
    &'static str,
);

/// Runs each statement on the same rows. Returns the described parameter types
/// and the rows, joined as `a,b|c,d`.
fn run(cases: &'static [Case]) -> Vec<(&'static str, Vec<i32>, String)> {
    with_wire_fixture(move |fixture| async move {
        let mut session = fixture.connect().await;
        for statement in [
            "CREATE TABLE t (k INT, w TEXT)",
            "CREATE TABLE u (id INT PRIMARY KEY, w TEXT)",
            "INSERT INTO t VALUES (1, 'one'), (2, 'two')",
        ] {
            session.rows(statement).await;
        }
        let mut outcomes = Vec::new();
        for (sql, parameters, ..) in cases {
            session.rows("DELETE FROM u").await;
            session.rows("INSERT INTO u VALUES (1, 'public')").await;
            let (described, rows) = session.described_rows(sql, &[], parameters).await;
            outcomes.push((*sql, described, render(rows)));
        }
        outcomes
    })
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

fn expectations(cases: &[Case]) -> Vec<(&'static str, Vec<i32>, String)> {
    cases
        .iter()
        .map(|(sql, _, types, rows)| (*sql, types.to_vec(), (*rows).to_owned()))
        .collect()
}

const AGGREGATES: [Case; 6] = [
    (
        "SELECT string_agg(w, $1 ORDER BY k) FROM t",
        &["-"],
        &[TEXT],
        "one-two",
    ),
    (
        "SELECT string_agg($1, $2) FROM t",
        &["a", ","],
        &[TEXT, TEXT],
        "a,a",
    ),
    (
        "SELECT k, string_agg(w, $1) FILTER (WHERE k > $2) FROM t GROUP BY k ORDER BY k",
        &["-", "0"],
        &[TEXT, INT4],
        "1,one|2,two",
    ),
    (
        "SELECT string_agg(E'\\\\x01'::bytea, $1) FROM t",
        &["\\x02"],
        &[BYTEA],
        "\\x010201",
    ),
    (
        "UPDATE u SET w = (SELECT string_agg(w, $1 ORDER BY k) FROM t) RETURNING w",
        &["+"],
        &[TEXT],
        "one+two",
    ),
    (
        "INSERT INTO u (id, w) SELECT 2, string_agg(w, $1 ORDER BY k) FROM t RETURNING w",
        &["+"],
        &[TEXT],
        "one+two",
    ),
];

const CATALOG_COLUMNS: [Case; 4] = [
    (
        "SELECT count(*) FROM (SELECT nspname AS x FROM pg_namespace) d WHERE x = $1",
        &["public"],
        &[NAME],
        "1",
    ),
    (
        "WITH d AS (SELECT nspname AS x FROM pg_namespace) SELECT count(*) FROM d WHERE x = $1",
        &["public"],
        &[NAME],
        "1",
    ),
    (
        "SELECT count(*) FROM (SELECT x FROM (SELECT nspname AS x FROM pg_namespace) a) d \
         WHERE x IN ($1, $2)",
        &["public", "zz"],
        &[NAME, NAME],
        "1",
    ),
    (
        "DELETE FROM u WHERE w IN \
         (SELECT x FROM (SELECT nspname AS x FROM pg_namespace) d WHERE x = $1) RETURNING id",
        &["public"],
        &[NAME],
        "1",
    ),
];

#[test]
fn should_type_the_parameters_of_string_agg() {
    // Arrange
    let expected = expectations(&AGGREGATES);

    // Act
    let outcomes = run(&AGGREGATES);

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_type_a_parameter_beside_a_catalog_column_of_a_derived_table() {
    // Arrange
    let expected = expectations(&CATALOG_COLUMNS);

    // Act
    let outcomes = run(&CATALOG_COLUMNS);

    // Assert
    assert_eq!(outcomes, expected);
}
