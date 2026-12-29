//! A query's implicit COMMIT runs on its statement worker only when it
//! publishes nothing; staged writes keep their separate commit worker.
use super::super::{transactions, SessionState};
use super::{run_batch, Arc, Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;

fn fixture() -> (Arc<Cassie>, CassieSession, SessionState) {
    fixture_with_config(CassieRuntimeConfig::default())
}

fn fixture_with_config(config: CassieRuntimeConfig) -> (Arc<Cassie>, CassieSession, SessionState) {
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config).unwrap());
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
    run_preflighted(cassie, session, state, sql, parsed)
}

fn run_preflighted(
    cassie: &Arc<Cassie>,
    session: &CassieSession,
    state: &mut SessionState,
    sql: &str,
    parsed: transactions::MessageStatements,
) -> Vec<u8> {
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

/// Refs #1864
#[test]
fn should_share_one_preflight_parse_until_a_type_changes() {
    // Arrange
    // The result cache would keep the producer's output lease alive.
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let (cassie, session, mut state) = fixture_with_config(config);
    let sql = "SELECT ('(1,2)'::pair).b AS b";
    cassie
        .execute_sql(&session, "CREATE TYPE pair AS (a INT, b INT)", vec![])
        .unwrap();
    let preflight = || transactions::preflight(&cassie, &session, &[sql.into()], &[0]).unwrap();
    let old = preflight();
    let repeat = preflight();

    // Act
    let shared = std::ptr::eq(
        old[0].as_ref().unwrap().raw_sql.as_str(),
        repeat[0].as_ref().unwrap().raw_sql.as_str(),
    );
    for change in ["DROP TYPE pair", "CREATE TYPE pair AS (b INT, a INT)"] {
        cassie.execute_sql(&session, change, vec![]).unwrap();
    }
    let fresh = preflight();
    let same_after_change = std::ptr::eq(
        old[0].as_ref().unwrap().raw_sql.as_str(),
        fresh[0].as_ref().unwrap().raw_sql.as_str(),
    );
    let output = run_preflighted(&cassie, &session, &mut state, sql, old);
    drop((repeat, fresh));

    // Assert
    let row = b"D\0\0\0\x0b\0\x01\0\0\0\x011";
    assert!(output.windows(row.len()).any(|frame| frame == row));
    assert_eq!(ready_state(&output), b'I');
    let metrics = cassie.runtime().snapshot();
    assert_eq!(metrics.execution_result_cache.entries, 0);
    assert_eq!(metrics.query.current_accounted_memory_bytes, 0);
    assert!(!same_after_change);
    assert!(shared);
}

/// Refs #1864
#[test]
fn should_keep_batch_preflight_parses_independently_owned() {
    // Arrange
    let (cassie, session, _) = fixture();
    let sql = "SELECT 1 AS answer";

    // Act
    let batch =
        transactions::preflight(&cassie, &session, &[sql.into(), sql.into()], &[0, 20]).unwrap();

    // Assert
    assert_eq!(batch[0].as_ref().unwrap().raw_sql, sql);
    assert_eq!(batch[1].as_ref().unwrap().raw_sql, sql);
    assert!(!std::ptr::eq(
        batch[0].as_ref().unwrap().raw_sql.as_str(),
        batch[1].as_ref().unwrap().raw_sql.as_str(),
    ));
}

/// Refs #1864
#[test]
fn should_skip_notice_resolution_for_select_even_with_a_cte() {
    // Arrange
    let (cassie, session, _) = fixture();
    let parse = |sql| {
        cassie
            .parse_statement_for_session(Some(&session), sql)
            .unwrap()
    };
    let select = parse("WITH t AS (SELECT 1 AS id) SELECT id FROM t");
    let create = parse("CREATE TABLE IF NOT EXISTS ledger (id INT)");
    super::NOTICE_CHECKS.take();

    // Act
    let simple = super::statement_notice(&cassie, &session, &select, true);
    let batch = super::statement_notice(&cassie, &session, &select, false);
    let checks = super::NOTICE_CHECKS.take();
    let notice = super::statement_notice(&cassie, &session, &create, true);

    // Assert
    assert!(simple.is_none());
    assert!(batch.is_none());
    assert_eq!(notice.unwrap().code, "42P07");
    assert_eq!(super::NOTICE_CHECKS.take(), 1);
    assert_eq!(checks, 0);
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
