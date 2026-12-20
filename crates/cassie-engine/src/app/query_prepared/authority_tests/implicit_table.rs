use super::*;

#[test]
fn should_forward_worker_authority_to_implicit_table_creation() {
    // Arrange: create an actual implicit owner before the real wire worker runs.
    let (cassie, session) = fixture();
    session
        .begin_implicit_transaction()
        .expect("implicit owner");
    let owner = session.transaction_unique_owner_id();
    let epoch = session.rollback_epoch_for_test();
    let (observed_tx, observed_rx) = mpsc::sync_channel(1);
    let _hook =
        super::super::authority_test_hooks::install_on_implicit_ddl(&cassie, &session, observed_tx);

    // Act: the hook must observe the actual authority received by implicit DDL.
    let result = run_entry_sql(
        &cassie,
        &session,
        PgwireEntry::Text,
        "CREATE TABLE worker_authority (id BIGINT PRIMARY KEY)",
    );
    let observed = observed_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("implicit DDL authority");
    let schema = cassie.catalog.get_schema("worker_authority");

    // Assert
    assert!(result.is_ok());
    assert_eq!(observed, Some((owner, epoch)));
    assert!(schema.is_some());
    assert_eq!(session.transaction_status(), "idle");
}
