//! A query's implicit COMMIT runs on its statement worker only when it
//! publishes nothing; staged writes keep their separate commit worker.
use super::super::{transactions, SessionState};
use super::{run_batch, Arc, Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;

fn fixture() -> (Arc<Cassie>, CassieSession, SessionState) {
    let cassie =
        Arc::new(Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap());
    cassie.startup().unwrap();
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(&session, "CREATE TABLE ledger (id INT)", vec![])
        .unwrap();
    let mut state = SessionState::new(&cassie.runtime().limits());
    state.session = Some(session.clone());
    state.backend_registration = Some(cassie.runtime().register_pgwire_backend());
    (cassie, session, state)
}

/// Runs one simple query through its statement and finish phases.
fn simple_query(
    cassie: &Arc<Cassie>,
    session: &CassieSession,
    state: &mut SessionState,
    sql: &str,
) -> Vec<u8> {
    let parsed = transactions::preflight(cassie, session, &[sql.into()], &[0]).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut output = Vec::new();
        let (operation, active) = run_batch(
            Arc::clone(cassie),
            cassie.runtime(),
            &mut output,
            state,
            session,
            (vec![sql.into()], sql.into(), None),
            parsed,
        )
        .await
        .unwrap();
        transactions::finish_query(
            Arc::clone(cassie),
            cassie.runtime(),
            &mut output,
            state,
            &operation,
            active,
        )
        .await
        .unwrap();
        output
    })
}

fn commit_workers(cassie: &Cassie) -> u64 {
    cassie
        .runtime()
        .snapshot()
        .pgwire
        .blocking_started_total
        .get("pgwire_implicit_commit")
        .copied()
        .unwrap_or(0)
}

fn ready_state(output: &[u8]) -> u8 {
    assert_eq!(output[output.len() - 6], b'Z', "ends with ReadyForQuery");
    output[output.len() - 1]
}

#[test]
fn should_commit_a_read_on_its_statement_worker() {
    // Arrange
    let (cassie, session, mut state) = fixture();
    let before = commit_workers(&cassie);

    // Act
    let output = simple_query(&cassie, &session, &mut state, "SELECT id FROM ledger");

    // Assert
    assert_eq!(commit_workers(&cassie), before);
    assert!(!session.is_transaction_active());
    assert_eq!(ready_state(&output), b'I');
}

#[test]
fn should_commit_a_staged_write_on_its_own_worker() {
    // Arrange
    let (cassie, session, mut state) = fixture();
    let before = commit_workers(&cassie);

    // Act
    let output = simple_query(
        &cassie,
        &session,
        &mut state,
        "INSERT INTO ledger VALUES (4)",
    );

    // Assert
    assert_eq!(commit_workers(&cassie), before + 1);
    assert!(!session.is_transaction_active());
    assert_eq!(ready_state(&output), b'I');
    let reader = cassie.create_session("root", None);
    let rows = cassie
        .execute_sql(&reader, "SELECT id FROM ledger", vec![])
        .unwrap();
    assert_eq!(rows.row_count(), 1);
}
