//! A derived table's column keeps the type of the subquery that computes it.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use super::{support_pgwire as wire, support_type_metadata_contract as wire_queries};
use cassie::types::Value;

const SETUP: [&str; 4] = [
            "CREATE TABLE shoppers (id BIGINT PRIMARY KEY, name TEXT)",
            "CREATE TABLE baskets (id BIGINT PRIMARY KEY, shopper BIGINT, qty INT, price NUMERIC(10,2), day DATE)",
            "INSERT INTO shoppers VALUES (1, 'a'), (2, 'b'), (3, NULL)",
            "INSERT INTO baskets VALUES (1, 1, 3, 1.50, '2026-01-01'), (2, 1, 4, 2.50, '2026-01-05'), (3, 2, 5, 4.25, '2026-01-03')",
];

fn fixture() -> SqlFixture {
    sql_fixture("derived-subquery-columns", &SETUP)
}

fn text(fixture: &SqlFixture, sql: &str) -> String {
    match fixture.execute(sql) {
        Ok(result) => match &result.rows()[0][0] {
            Value::String(text) => text.clone(),
            other => format!("{other:?}"),
        },
        Err(error) => error.to_string(),
    }
}

#[test]
fn should_aggregate_a_derived_column_that_a_subquery_computes() {
    // Arrange
    let fixture = fixture();
    let cases = [
        ("(SELECT count(*) FROM baskets)", "sum(n)", "9"),
        ("(SELECT count(*) FROM baskets b WHERE b.shopper = s.id)", "sum(n)", "3"),
        ("(SELECT sum(b.price) FROM baskets b WHERE b.shopper = s.id)", "sum(n)", "8.25"),
        ("(SELECT max(b.qty) FROM baskets b WHERE b.shopper = s.id)", "avg(n)::numeric(5,2)", "4.50"),
        ("(SELECT b.qty FROM baskets b WHERE b.id = s.id)", "sum(n)", "12"),
        ("(SELECT max(b.day) FROM baskets b WHERE b.shopper = s.id)", "max(n)", "2026-01-05"),
        ("CASE WHEN s.id = 1 THEN (SELECT count(*) FROM baskets b WHERE b.shopper = s.id) ELSE 0 END", "sum(n)", "2"),
        ("(SELECT t.c FROM (SELECT (SELECT count(*) FROM baskets b WHERE b.shopper = s.id) AS c) t)", "sum(n)", "3"),
        ("(SELECT s.id)", "sum(n)", "6"),
    ];

    // Act
    let answers = cases.map(|(column, aggregate, _)| {
        text(
            &fixture,
            &format!("SELECT ({aggregate})::text FROM (SELECT {column} AS n FROM shoppers s) d"),
        )
    });

    // Assert
    let expected = cases.map(|(_, _, expected)| expected.to_owned());
    assert_eq!(answers, expected);
}

#[test]
fn should_reject_a_sum_of_a_derived_text_subquery() {
    // Arrange
    let fixture = fixture();
    let sql = "SELECT sum(n) FROM (SELECT (SELECT max(o.name) FROM shoppers o WHERE o.id = s.id) AS n FROM shoppers s) d";

    // Act
    let answer = text(&fixture, sql);

    // Assert
    assert!(
        answer.contains("function sum(text) does not exist"),
        "{answer}"
    );
}

#[test]
fn should_give_a_parameter_the_type_of_a_derived_subquery_column() {
    // Arrange
    let setup = SETUP.map(|sql| (sql, Vec::new()));
    let sql = "SELECT id FROM (SELECT s.id, (SELECT count(*) FROM baskets b WHERE b.shopper = s.id) AS n FROM shoppers s) d WHERE n > $1 ORDER BY id";
    let cycle = vec![
        wire::parse_frame("", sql),
        wire::describe_statement_frame(""),
        wire::bind_frame("", "", &["0"]),
        wire::execute_frame(""),
        wire::sync_frame(),
    ];

    // Act
    let answers = wire_queries::run_cycles("derived-subquery-parameter", &setup, vec![cycle]);

    // Assert
    let frames = &answers[0];
    wire_queries::assert_success(frames);
    let types = frames
        .iter()
        .find(|(tag, _)| *tag == b't')
        .map(|(_, payload)| wire::parse_parameter_description(payload));
    let ids = wire::data_rows(frames).concat();
    assert_eq!(types, Some(vec![20]));
    assert_eq!(ids, [Some("1".to_owned()), Some("2".to_owned())]);
}
