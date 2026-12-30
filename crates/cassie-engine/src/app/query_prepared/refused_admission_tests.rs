use super::*;
use crate::app::SessionTransactionStatus;
use crate::config::CassieRuntimeConfig;
use crate::sql::ast::ParsedStatement;
use cassie_runtime::cache::ExecutionMode;

fn fixture() -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.max_query_workers = 1;
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    session
        .begin_transaction(None)
        .expect("explicit transaction");
    (cassie, session)
}

fn prepare(
    cassie: &Cassie,
    operation: &CassieSession,
    parsed: &ParsedStatement,
    cancellation: &QueryCancellationHandle,
) -> PgwireQueryAdmission {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(cassie.prepare_pgwire_query_admission(operation, &parsed.statement, cancellation))
        .expect("typed admission decision")
}

#[test]
fn should_return_extended_capacity_refusal_without_retiring_the_transaction() {
    // Arrange
    let (cassie, session) = fixture();
    let original = session.transaction_unique_owner_id();
    let operation = session.with_new_wire_operation();
    let held = cassie
        .runtime
        .try_begin_running_query()
        .expect("sole worker");
    let cancellation = QueryCancellationHandle::new();
    let read = "SELECT 1";
    let parsed = crate::sql::parse_statement(read).expect("read");
    let fingerprint = crate::runtime::sql_fingerprint(&parsed);
    let started = Instant::now();
    let admission = PgwireQueryAdmission {
        runtime: Arc::downgrade(&cassie.runtime),
        cancellation: cancellation.clone(),
        started,
        controls: cassie.pgwire_query_controls(&operation, &cancellation, started),
        worker: PgwireWorkerAdmission::Refused(query_admission_exhausted()),
        #[cfg(feature = "transport-test-hooks")]
        observed: None,
    };
    let rollback = session.with_new_wire_operation();
    let rollback_sql = "ROLLBACK";
    let rollback_parsed = crate::sql::parse_statement(rollback_sql).expect("rollback");
    let rollback_cancel = QueryCancellationHandle::new();
    let rollback_admission = prepare(&cassie, &rollback, &rollback_parsed, &rollback_cancel);

    // Act
    let result = cassie.execute_admitted_parsed_sql_retaining_controls(
        &operation,
        (parsed, read),
        fingerprint,
        (Vec::new(), &[]),
        ExecutionMode::ExtendedQuery,
        (&cancellation, Some(admission)),
    );
    let owner = session.transaction_unique_owner_id();
    let status = session.transaction_status_snapshot();
    let rolled_back = cassie.execute_admitted_pgwire_sql_retaining_controls(
        &rollback,
        (rollback_sql, rollback_sql),
        (&rollback_cancel, Some(rollback_admission)),
    );
    drop(held);

    // Assert
    assert_eq!(
        result
            .map(|_| ())
            .expect_err("capacity refusal")
            .descriptor()
            .sql_state,
        "53300"
    );
    assert!(operation.operation_was_rejected());
    assert_eq!(owner, original);
    assert_eq!(status, SessionTransactionStatus::InTransaction);
    assert_eq!(
        rolled_back
            .expect("rollback while capacity is held")
            .0
            .command(),
        "ROLLBACK"
    );
    assert_eq!(
        session.transaction_status_snapshot(),
        SessionTransactionStatus::Idle
    );
}

#[test]
fn should_return_cancellation_for_a_refused_simple_statement_in_a_transaction() {
    // Arrange
    let (cassie, session) = fixture();
    let original = session.transaction_unique_owner_id();
    let operation = session.with_new_wire_operation();
    let held = cassie
        .runtime
        .try_begin_running_query()
        .expect("sole worker");
    let cancellation = QueryCancellationHandle::new();
    cancellation.cancel();
    let write = "INSERT INTO admission_rows VALUES (42) ON CONFLICT DO NOTHING";
    let parsed = crate::sql::parse_statement(write).expect("upsert");
    let admission = prepare(&cassie, &operation, &parsed, &cancellation);
    assert!(matches!(
        &admission.worker,
        PgwireWorkerAdmission::Refused(CassieError::QueryCanceled)
    ));

    // Act
    let result = cassie.execute_admitted_pgwire_sql_retaining_controls(
        &operation,
        (write, write),
        (&cancellation, Some(admission)),
    );
    drop(held);

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert!(operation.operation_was_rejected());
    assert_eq!(session.transaction_unique_owner_id(), original);
    assert_eq!(
        session.transaction_status_snapshot(),
        SessionTransactionStatus::InTransaction
    );
}
