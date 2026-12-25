//! Scheduled retention of a table that is larger than one batch.

use crate::support_sql::canonical_test_collection;
use crate::support_sql_fixture::sql_fixture;
use cassie::types::Value;
use cassie_runtime::QueryResult;
use serde_json::json;

/// Refs #2085.
#[test]
fn should_delete_an_expired_row_behind_more_fresh_rows_than_one_batch_reads() {
    // Arrange
    let fixture = sql_fixture(
        "retention-last-row",
        &[
            "CREATE TABLE events (id INT PRIMARY KEY, event_at TIMESTAMP NOT NULL)",
            "CREATE RETENTION POLICY keep ON events USING event_at RETAIN FOR '1 day'",
            "ALTER RETENTION POLICY keep SCHEDULE DAILY START AT '2026-01-03T00:00:00Z'",
        ],
    );
    let rows = (0..257)
        .map(|id| {
            let day = if id == 256 {
                "2026-01-01"
            } else {
                "2026-01-02"
            };
            let row = json!({"id": id, "event_at": format!("{day}T12:00:00Z")});
            (Some(format!("row-{id:03}")), row)
        })
        .collect();
    fixture
        .cassie
        .midge
        .put_documents(&canonical_test_collection(&fixture.cassie, "events"), rows)
        .expect("store the rows in the order of their ids");

    // Act
    let enforced = fixture.execute("ENFORCE RETENTION POLICY keep DUE AT '2026-01-03T00:00:00Z'");

    // Assert
    assert_eq!(
        enforced.as_ref().map(QueryResult::command).ok(),
        Some("ENFORCE RETENTION 1"),
        "the only expired row is the last one of 257"
    );
    assert_eq!(
        fixture.rows("SELECT count(*) FROM events WHERE event_at < '2026-01-02'"),
        [[Value::Int64(0)]]
    );
}
