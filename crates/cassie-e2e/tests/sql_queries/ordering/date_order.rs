//! `ORDER BY` with a `LIMIT` on a date, timestamp or time column follows time,
//! also for years before 1 and after 9999, whose text does not. The expected
//! ids are those of PostgreSQL 18.6.

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const ROWS: &str = "INSERT INTO days VALUES \
     (1, '2026-01-05', '2026-01-05 10:00:00.5', '10:00'), \
     (2, '0044-03-15 BC', '0044-03-15 10:00:00 BC', '09:59:59.5'), \
     (3, NULL, NULL, NULL), \
     (4, '12000-02-29', '12000-02-29 10:00:00', '24:00'), \
     (5, '0001-12-31 BC', '0001-12-31 23:59:59 BC', '00:30'), \
     (6, '-infinity', '-infinity', '23:00'), \
     (7, 'infinity', 'infinity', '12:00')";

fn fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE days (id INT PRIMARY KEY, d DATE, at TIMESTAMP, t TIME)",
            ROWS,
        ],
    )
}

fn ids(fixture: &SqlFixture, sql: &str) -> Vec<i64> {
    fixture
        .rows(sql)
        .iter()
        .map(|row| row[0].as_i64().expect("integer id"))
        .collect()
}

#[test]
fn should_order_dates_by_time_with_limit() {
    // Arrange
    let fixture = fixture("date_order_limit");

    // Act
    let first = ids(&fixture, "SELECT id FROM days ORDER BY d LIMIT 4");
    let last = ids(&fixture, "SELECT id FROM days ORDER BY d DESC LIMIT 4");
    let page = ids(&fixture, "SELECT id FROM days ORDER BY d LIMIT 2 OFFSET 2");

    // Assert
    assert_eq!(first, vec![6, 2, 5, 1]);
    assert_eq!(last, vec![3, 7, 4, 1]);
    assert_eq!(page, vec![5, 1]);
}

#[test]
fn should_order_timestamps_by_time_with_limit() {
    // Arrange
    let fixture = fixture("timestamp_order_limit");

    // Act
    let first = ids(&fixture, "SELECT id FROM days ORDER BY at LIMIT 4");
    let last = ids(&fixture, "SELECT id FROM days ORDER BY at DESC LIMIT 4");

    // Assert
    assert_eq!(first, vec![6, 2, 5, 1]);
    assert_eq!(last, vec![3, 7, 4, 1]);
}

#[test]
fn should_order_times_with_limit() {
    // Arrange
    let fixture = fixture("time_order_limit");

    // Act
    let first = ids(&fixture, "SELECT id FROM days ORDER BY t LIMIT 4");
    let last = ids(&fixture, "SELECT id FROM days ORDER BY t DESC LIMIT 3");

    // Assert
    assert_eq!(first, vec![5, 2, 1, 7]);
    assert_eq!(last, vec![3, 4, 6]);
}
