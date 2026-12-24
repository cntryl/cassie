//! A subquery over the table of the outer query compares its rows with the
//! outer row, also through a derived table that selects `*`.

use crate::support_pgwire as wire;
use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use crate::support_wire_queries::{assert_success, run_cycles};
use cassie::types::Value;

/// Queries and the answers of PostgreSQL 18.6 over the rows of `SETUP`, one
/// per line and separated by a tab. They combine derived tables over `n1`,
/// comparisons with the outer row, both spellings of the outer table, and
/// `EXISTS`, `NOT EXISTS`, a scalar count and `IN`.
const COMPARISON: &str = include_str!("../../fixtures/own_table_subqueries.tsv");

const SETUP: [&str; 2] = [
    "CREATE TABLE n1 (k INT PRIMARY KEY, u BIGINT)",
    "INSERT INTO n1 VALUES (1, 7), (2, 8), (3, 99), (4, 7), (5, NULL)",
];

const DERIVED: &str = "(SELECT * FROM n1 WHERE k < 3) q";

/// The rows as text, or the error.
fn answer(fixture: &SqlFixture, sql: &str) -> String {
    let cell = |value: &Value| match value {
        Value::Null => "-".to_owned(),
        Value::Int64(value) => value.to_string(),
        other => format!("{other:?}"),
    };
    match fixture.execute(sql) {
        Ok(result) => result
            .rows()
            .iter()
            .map(|row| row.iter().map(cell).collect::<Vec<_>>().join("|"))
            .collect::<Vec<_>>()
            .join(" "),
        Err(error) => error.to_string(),
    }
}

/// The queries of `COMPARISON` that `fixture` answers otherwise.
fn differences(fixture: &SqlFixture) -> Vec<String> {
    COMPARISON
        .lines()
        .filter_map(|line| {
            let (query, expected) = line.split_once('\t').expect("query and answer");
            let actual = answer(fixture, query);
            (actual != expected).then(|| format!("{actual:?} for {expected:?}: {query}"))
        })
        .collect()
}

#[test]
fn should_compare_derived_tables_of_the_outer_table_as_postgresql_does() {
    // Arrange
    let fixture = sql_fixture("own-table-comparison", &SETUP);

    // Act
    let differences = differences(&fixture);

    // Assert
    assert_eq!(differences, Vec::<String>::new());
}

#[test]
fn should_compare_derived_tables_of_the_outer_table_through_an_index() {
    // Arrange
    let fixture = sql_fixture("own-table-indexed", &SETUP);
    fixture
        .execute("CREATE INDEX n1_u ON n1 (u)")
        .expect("index the compared column");

    // Act
    let differences = differences(&fixture);

    // Assert
    assert_eq!(differences, Vec::<String>::new());
}

#[test]
fn should_compare_the_outer_row_through_a_cte_and_two_levels() {
    // Arrange
    let fixture = sql_fixture("own-table-nested", &SETUP);
    let cases = [
        (
            format!("SELECT k FROM n1 WHERE EXISTS (SELECT 1 FROM n1 m WHERE m.k = n1.k AND EXISTS (SELECT 1 FROM {DERIVED} WHERE q.u = n1.u)) ORDER BY k"),
            "1 2 4",
        ),
        (
            "SELECT k FROM n1 WHERE EXISTS (WITH q AS (SELECT * FROM n1 WHERE k < 3) SELECT 1 FROM q WHERE q.u = n1.u) ORDER BY k".to_owned(),
            "1 2 4",
        ),
        (
            format!("SELECT k FROM n1 WHERE EXISTS (SELECT 1 FROM {DERIVED} WHERE u = 7) ORDER BY k"),
            "1 2 3 4 5",
        ),
    ];

    // Act
    let answers = cases.each_ref().map(|(sql, _)| answer(&fixture, sql));

    // Assert
    assert_eq!(answers, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_change_only_the_rows_that_match_the_outer_row() {
    // Arrange
    let cases = [
        (
            format!("DELETE FROM n1 WHERE EXISTS (SELECT 1 FROM {DERIVED} WHERE q.u = n1.u)"),
            "3|99 5|-",
        ),
        (
            format!("DELETE FROM n1 o WHERE NOT EXISTS (SELECT 1 FROM {DERIVED} WHERE q.u = o.u)"),
            "1|7 2|8 4|7",
        ),
        (
            format!("UPDATE n1 SET u = 0 WHERE EXISTS (SELECT 1 FROM {DERIVED} WHERE q.u = n1.u)"),
            "1|0 2|0 3|99 4|0 5|-",
        ),
        (
            format!("UPDATE n1 SET u = (SELECT count(*) FROM {DERIVED} WHERE q.u = n1.u)"),
            "1|1 2|1 3|0 4|1 5|0",
        ),
    ];

    // Act
    let tables = cases.each_ref().map(|(sql, _)| {
        let fixture = sql_fixture("own-table-writes", &SETUP);
        fixture.execute(sql).expect("change rows");
        answer(&fixture, "SELECT k, u FROM n1 ORDER BY k")
    });

    // Assert
    assert_eq!(tables, cases.map(|(_, expected)| expected.to_owned()));
}

#[test]
fn should_reject_names_that_a_derived_table_does_not_have() {
    // Arrange
    let fixture = sql_fixture("own-table-names", &SETUP);

    // Act
    let unknown = fixture.execute("SELECT q.nothing FROM (SELECT * FROM n1) q");
    let hidden = fixture.execute("SELECT n1.u FROM (SELECT * FROM n1) q");
    let known = answer(
        &fixture,
        "SELECT q.u FROM (SELECT * FROM n1) q WHERE q.k = 1",
    );

    // Assert
    assert!(unknown.is_err());
    assert!(hidden.is_err());
    assert_eq!(known, "7");
}

#[test]
fn should_delete_only_matching_rows_over_pgwire() {
    // Arrange
    let select = format!(
        "SELECT k FROM n1 WHERE EXISTS (SELECT 1 FROM {DERIVED} WHERE q.u = n1.u) ORDER BY k"
    );
    let delete = format!("DELETE FROM n1 WHERE EXISTS (SELECT 1 FROM {DERIVED} WHERE q.u = n1.u)");
    let cycles = [
        SETUP[0],
        SETUP[1],
        &select,
        &delete,
        "SELECT k FROM n1 ORDER BY k",
    ]
    .iter()
    .map(|sql| vec![wire::simple_query_frame(sql)])
    .collect();

    // Act
    let frames = run_cycles("own-table-wire", &[], cycles);

    // Assert
    for cycle in &frames {
        assert_success(cycle);
    }
    let keys = |cycle: &[(u8, Vec<u8>)]| {
        wire::data_rows(cycle)
            .into_iter()
            .flatten()
            .flatten()
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&frames[2]), ["1", "2", "4"]);
    assert_eq!(keys(&frames[4]), ["3", "5"]);
}
