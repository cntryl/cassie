//! An array parameter of a date or time type is converted with the session time
//! zone when the column has another one (#2229). The expected texts are those of
//! PostgreSQL 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows};

const TIMESTAMP: i32 = 1114;
const TIMESTAMP_ARRAY: i32 = 1115;
const DATE_ARRAY: i32 = 1182;
const TIMESTAMPTZ_ARRAY: i32 = 1185;

/// Runs each write with its declared parameter type in New York, then reads the
/// arrays that the table holds.
fn held_after(writes: &'static [(&'static str, i32, &'static str)]) -> Rows {
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session.rows("SET TIME ZONE 'America/New_York'").await;
        session
            .rows("CREATE TABLE zoned (id INT PRIMARY KEY, a TIMESTAMPTZ[], n TIMESTAMP[])")
            .await;
        for &(sql, declared, parameter) in writes {
            session.described_rows(sql, &[declared], &[parameter]).await;
        }
        session
            .rows("SELECT CAST(a AS TEXT), CAST(n AS TEXT) FROM zoned ORDER BY id")
            .await
    })
}

#[test]
fn should_convert_the_elements_of_an_array_parameter_to_the_type_of_the_column() {
    // Arrange
    const WRITES: [(&str, i32, &str); 6] = [
        (
            "INSERT INTO zoned (id, a) VALUES (1, $1)",
            TIMESTAMP_ARRAY,
            "{2026-01-01 00:00:00}",
        ),
        (
            "INSERT INTO zoned (id, n) VALUES (2, $1)",
            TIMESTAMPTZ_ARRAY,
            "{2026-01-01 03:00:00+00}",
        ),
        (
            "INSERT INTO zoned (id, a) VALUES (3, $1)",
            DATE_ARRAY,
            "{2026-01-01}",
        ),
        (
            "UPDATE zoned SET a[2] = $1 WHERE id = 3",
            TIMESTAMP,
            "2026-01-09 00:00:00",
        ),
        (
            "UPDATE zoned SET a = a || $1 WHERE id = 3",
            TIMESTAMP,
            "2026-01-10 00:00:00",
        ),
        (
            "INSERT INTO zoned (id, a) VALUES (4, ARRAY[$1])",
            TIMESTAMP,
            "2026-01-01 00:00:00",
        ),
    ];

    // Act
    let held = held_after(&WRITES);

    // Assert
    let text = |value: &str| Some(value.to_owned());
    assert_eq!(
        held,
        vec![
            vec![text(r#"{"2026-01-01 00:00:00-05"}"#), None],
            vec![None, text(r#"{"2025-12-31 22:00:00"}"#)],
            vec![
                text(
                    r#"{"2026-01-01 00:00:00-05","2026-01-09 00:00:00-05","2026-01-10 00:00:00-05"}"#
                ),
                None
            ],
            vec![text(r#"{"2026-01-01 00:00:00-05"}"#), None],
        ]
    );
}
