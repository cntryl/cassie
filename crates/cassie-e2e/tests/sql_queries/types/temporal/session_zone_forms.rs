//! `BETWEEN`, `IN` and simple `CASE` read the session time zone (#2021).

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn new_york(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "SET TIME ZONE 'America/New_York'",
            "CREATE TABLE zone_forms (id INT, at TIMESTAMPTZ, local_at TIMESTAMP, day DATE)",
            "INSERT INTO zone_forms VALUES \
             (1, '2026-01-01 02:00:00+00', '2025-12-31 21:00:00', '2025-12-31')",
        ],
    )
}

fn matches_row(fixture: &SqlFixture, predicate: &str) -> bool {
    !fixture
        .rows(&format!("SELECT id FROM zone_forms WHERE {predicate}"))
        .is_empty()
}

fn answers(fixture: &SqlFixture, predicates: &[&str]) -> Vec<bool> {
    predicates
        .iter()
        .map(|predicate| matches_row(fixture, predicate))
        .collect()
}

#[test]
fn should_apply_the_session_time_zone_to_between() {
    // Arrange
    let fixture = new_york("issue-2021-between");
    let predicates = [
        "at BETWEEN DATE '2026-01-01' AND DATE '2026-01-02'",
        "at >= DATE '2026-01-01' AND at <= DATE '2026-01-02'",
        "at NOT BETWEEN DATE '2026-01-01' AND DATE '2026-01-02'",
        "at BETWEEN DATE '2025-12-31' AND DATE '2026-01-01'",
        "local_at BETWEEN at AND at",
        "at BETWEEN local_at AND local_at",
        "day BETWEEN TIMESTAMPTZ '2025-12-31 05:00:00+00' AND TIMESTAMPTZ '2025-12-31 06:00:00+00'",
        "at BETWEEN SYMMETRIC DATE '2026-01-02' AND DATE '2026-01-01'",
        "at BETWEEN SYMMETRIC local_at AND local_at",
    ];

    // Act
    let found = answers(&fixture, &predicates);

    // Assert
    assert_eq!(
        found,
        [false, false, true, true, true, true, true, false, true]
    );
}

#[test]
fn should_apply_the_session_time_zone_to_in_lists() {
    // Arrange
    let fixture = new_york("issue-2021-in-list");
    let predicates = [
        "at IN (TIMESTAMP '2025-12-31 21:00:00')",
        "at NOT IN (TIMESTAMP '2025-12-31 21:00:00')",
        "at IN (DATE '2026-01-01')",
        "local_at IN (at)",
        "at IN (local_at)",
        "day IN (TIMESTAMPTZ '2025-12-31 05:00:00+00')",
    ];

    // Act
    let found = answers(&fixture, &predicates);

    // Assert
    assert_eq!(found, [true, false, false, true, true, true]);
}

#[test]
fn should_apply_the_session_time_zone_to_simple_case() {
    // Arrange
    let fixture = new_york("issue-2021-simple-case");
    let predicates = [
        "CASE at WHEN TIMESTAMP '2025-12-31 21:00:00' THEN TRUE ELSE FALSE END",
        "CASE local_at WHEN at THEN TRUE ELSE FALSE END",
        "CASE day WHEN TIMESTAMPTZ '2025-12-31 05:00:00+00' THEN TRUE ELSE FALSE END",
    ];

    // Act
    let found = answers(&fixture, &predicates);

    // Assert
    assert_eq!(found, [true, true, true]);
}

#[test]
fn should_apply_the_session_time_zone_to_quantified_comparisons() {
    // Arrange
    let fixture = new_york("issue-2021-quantified");
    let predicates = [
        "at = ANY (ARRAY[TIMESTAMP '2025-12-31 21:00:00'])",
        "at IN (SELECT TIMESTAMP '2025-12-31 21:00:00')",
        "at = ANY (SELECT TIMESTAMP '2025-12-31 21:00:00')",
        "at > ALL (SELECT DATE '2025-12-31')",
    ];

    // Act
    let found = answers(&fixture, &predicates);

    // Assert
    assert_eq!(found, [true, true, true, true]);
}

#[test]
fn should_apply_the_session_time_zone_to_array_comparisons() {
    // Arrange
    let fixture = new_york("issue-2021-arrays");
    let predicates = [
        "at = ANY (ARRAY[local_at])",
        "at <> ALL (ARRAY[local_at])",
        "local_at = ANY (ARRAY[at])",
        "at = ANY (ARRAY[TIMESTAMP '1999-01-01 00:00:00', TIMESTAMP '2025-12-31 21:00:00'])",
        "day = ANY (ARRAY[TIMESTAMP '2025-12-31 00:00:00'])",
        "TIMESTAMPTZ '2026-01-01 02:00:00+00' = ANY (ARRAY[TIMESTAMP '2025-12-31 21:00:00'])",
    ];

    // Act
    let found = answers(&fixture, &predicates);

    // Assert
    assert_eq!(found, [true, false, true, true, true, true]);
}

#[test]
fn should_apply_the_session_time_zone_to_constant_comparisons() {
    // Arrange
    let fixture = new_york("issue-2021-constants");
    let sql = "SELECT \
        TIMESTAMPTZ '2026-01-01 02:00:00+00' IN (TIMESTAMP '2025-12-31 21:00:00'), \
        TIMESTAMPTZ '2026-01-01 02:00:00+00' BETWEEN DATE '2026-01-01' AND DATE '2026-01-02', \
        CASE TIMESTAMPTZ '2026-01-01 02:00:00+00' \
            WHEN TIMESTAMP '2025-12-31 21:00:00' THEN TRUE ELSE FALSE END";

    // Act
    let rows = fixture.rows(sql);

    // Assert
    assert_eq!(
        rows,
        vec![vec![
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(true)
        ]]
    );
}

#[test]
fn should_order_temporal_values_alike_in_every_session() {
    // Arrange
    let fixture = new_york("issue-2021-ordering-control");
    fixture
        .execute(
            "INSERT INTO zone_forms VALUES \
             (2, '2025-12-31 04:00:00+00', '2025-12-30 23:00:00', '2025-12-30')",
        )
        .expect("insert second row");

    // Act
    let ordered = fixture.rows("SELECT id FROM zone_forms ORDER BY at");
    let grouped = fixture.rows("SELECT COUNT(*) FROM zone_forms GROUP BY day");

    // Assert
    assert_eq!(ordered, vec![vec![Value::Int64(2)], vec![Value::Int64(1)]]);
    assert_eq!(grouped, vec![vec![Value::Int64(1)], vec![Value::Int64(1)]]);
}
