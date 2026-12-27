use super::ownership_tests::{
    cancellable, enforce, fixture, install_hook, rows, seed, sql, Boundary,
};
use crate::sql::ast::RetentionEnforcementMode;
use crate::types::Value;
use cassie_runtime::CassieError;
use std::time::Instant;

const AT: &str = "2026-01-10T00:00:00Z";

/// Refs #2053.
#[test]
fn should_continue_a_canceled_enforcement_after_its_last_committed_batch() {
    // Arrange
    let cassie = fixture();
    seed(&cassie, 300, "2026-01-01T00:00:00Z");
    for statement in [
        "CREATE TABLE kept (id INT PRIMARY KEY REFERENCES retention_events (id))",
        "INSERT INTO kept VALUES (5), (290)",
        "CREATE INDEX retention_events_at ON retention_events USING time_series (event_at) \
         WITH (bucket_width = '1 hour', partition_by = 'id')",
        "CREATE ROLLUP hourly ON retention_events USING time_bucket('1 hour', event_at) \
         GROUP BY id AGGREGATES COUNT(*) AS total",
        "REFRESH ROLLUP hourly",
    ] {
        sql(&cassie, statement);
    }
    let grouped = |filter: &str| {
        sql(
            &cassie,
            &format!(
                "SELECT id, COUNT(*) AS total FROM retention_events {filter} \
                 GROUP BY time_bucket('1 hour', event_at), id ORDER BY id"
            ),
        )
        .rows()
        .to_vec()
    };
    let (controls, cancellation) = cancellable();
    install_hook(Boundary::BeforeBatchPublication, move || {
        install_hook(Boundary::BeforeBatchPublication, move || {
            cancellation.cancel();
        });
    });

    // Act
    let canceled = enforce(&cassie, RetentionEnforcementMode::At, AT, &controls);
    let left = rows(&cassie);
    let left_grouped = (grouped(""), grouped("WHERE id >= 0"));
    let repeated = enforce(
        &cassie,
        RetentionEnforcementMode::At,
        AT,
        &cassie.runtime.query_controls(Instant::now()),
    );
    let kept = rows(&cassie);
    let kept_grouped = (grouped(""), grouped("WHERE id >= 0"));

    // Assert
    assert_eq!(
        canceled
            .map(|_| ())
            .map_err(|error| CassieError::from(error).descriptor().sql_state),
        Err("57014")
    );
    assert_eq!(left.len(), 45);
    assert_eq!(left_grouped.0, left_grouped.1);
    assert_eq!(
        repeated.expect("repeated command").command(),
        "ENFORCE RETENTION 43"
    );
    assert_eq!(kept, [5, 290].map(|id| vec![Value::Int64(id)]));
    assert_eq!(kept_grouped.0, kept_grouped.1);
    let policy = cassie
        .catalog
        .get_retention_policy("postgres.public.retention_policy")
        .expect("policy");
    assert_eq!(
        (policy.last_deleted_rows, policy.last_skipped_rows),
        (43, 2)
    );
}
