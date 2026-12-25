use super::*;
use crate::config::CassieRuntimeConfig;
use crate::runtime::RunningQueryGuard;
use std::time::Duration;

/// One worker, held by another request after `setup` runs in the session.
fn fixture(setup: &[&str]) -> (Cassie, CassieSession, RunningQueryGuard) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.max_query_workers = 1;
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    for sql in setup {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("session setup");
    }
    let held = cassie
        .runtime
        .try_begin_running_query()
        .expect("sole worker");
    (cassie, session, held)
}

/// The admission outcome, with the refusal's SQLSTATE.
fn outcome(worker: &PgwireWorkerAdmission) -> String {
    match worker {
        PgwireWorkerAdmission::Reserved(_) => "reserved".to_string(),
        PgwireWorkerAdmission::CompleteTransaction => "complete transaction".to_string(),
        PgwireWorkerAdmission::LocalTransactionControl => "local transaction control".to_string(),
        PgwireWorkerAdmission::Refused(error) => {
            format!("refused {}", error.descriptor().sql_state)
        }
    }
}

/// Admits `sql` while the only worker is held, releasing it after `release_after`
/// on a paused clock, so the waiter sees time pass only through timers.
fn admit_after(sql: &str, release_after: Duration) -> String {
    let (cassie, session, held) = fixture(&[]);
    let parsed = crate::sql::parse_statement(sql).expect("statement");
    let cancellation = QueryCancellationHandle::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("runtime")
        .block_on(async {
            let admission =
                cassie.prepare_pgwire_query_admission(&session, &parsed.statement, &cancellation);
            let release = async move {
                tokio::time::sleep(release_after).await;
                drop(held);
            };
            tokio::join!(admission, release).0
        })
        .map_or_else(
            || "no worker".to_string(),
            |admission| outcome(&admission.worker),
        )
}

#[test]
fn should_admit_a_ddl_statement_when_a_worker_frees_while_it_waits() {
    // Arrange
    let sql = "CREATE TABLE burst_admission (id INT PRIMARY KEY)";

    // Act
    let worker = admit_after(sql, Duration::from_millis(1));

    // Assert
    assert_eq!(worker, "reserved");
}

#[test]
fn should_admit_a_session_setting_when_a_worker_frees_while_it_waits() {
    // Arrange
    let sql = "SET search_path TO public";

    // Act
    let worker = admit_after(sql, Duration::from_millis(1));

    // Assert
    assert_eq!(worker, "reserved");
}

#[test]
fn should_keep_waiting_for_a_worker_until_the_statement_deadline() {
    // Arrange
    let sql = "SELECT 1";

    // Act
    let worker = admit_after(sql, Duration::from_secs(5));

    // Assert
    assert_eq!(worker, "reserved");
}

#[test]
fn should_end_the_worker_wait_with_the_statement_timeout() {
    // Arrange
    let (cassie, session, _held) = fixture(&["SET statement_timeout = 50"]);
    let parsed = crate::sql::parse_statement("SELECT 1").expect("statement");
    let cancellation = QueryCancellationHandle::new();

    // Act
    let admission = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(cassie.prepare_pgwire_query_admission(&session, &parsed.statement, &cancellation))
        .expect("statement takes a worker");

    // Assert
    assert_eq!(outcome(&admission.worker), "refused 57014");
}

#[test]
fn should_answer_idle_transaction_controls_without_a_worker() {
    // Arrange
    let outcomes = ["BEGIN", "COMMIT", "ROLLBACK"].map(|sql| {
        let (cassie, session, _held) = fixture(&[]);
        let parsed = crate::sql::parse_statement(sql).expect("transaction control");
        let cancellation = QueryCancellationHandle::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .expect("runtime");

        // Act
        runtime
            .block_on(cassie.prepare_pgwire_query_admission(
                &session,
                &parsed.statement,
                &cancellation,
            ))
            .and_then(|admission| {
                cassie
                    .execute_admitted_pgwire_sql_retaining_controls(
                        &session,
                        (sql, sql),
                        (&cancellation, Some(admission)),
                    )
                    .map(|(result, _)| result.command().to_owned())
                    .map_err(|error| error.to_string())
            })
            .unwrap_or_else(|error| error)
    });

    // Assert
    assert_eq!(outcomes, ["BEGIN", "COMMIT", "ROLLBACK"]);
}
