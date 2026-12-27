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

/// Refs #1874
#[test]
fn should_restore_worker_capacity_when_an_assigned_write_is_canceled() {
    use std::future::{poll_fn, Future};
    use std::pin::pin;
    use std::task::Poll;

    // Arrange
    let (cassie, session, held) =
        fixture(&["CREATE TABLE canceled_admission (id INT PRIMARY KEY)"]);
    let operation = session.with_new_wire_operation();
    let sql = "INSERT INTO canceled_admission VALUES (1)";
    let parsed = crate::sql::parse_statement(sql).expect("insert");
    let cancellation = QueryCancellationHandle::new();

    // Act
    let admission = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let mut waiting = pin!(cassie.prepare_pgwire_query_admission(
                &operation,
                &parsed.statement,
                &cancellation,
            ));
            assert!(
                poll_fn(|context| Poll::Ready(waiting.as_mut().poll(context)))
                    .await
                    .is_pending()
            );
            assert_eq!(cassie.runtime.queued_statement_count(), 1);
            drop(held);
            tokio::time::timeout(Duration::from_secs(5), waiting)
                .await
                .expect("released worker becomes available")
                .expect("typed admission decision")
        });
    assert!(matches!(
        &admission.worker,
        PgwireWorkerAdmission::Reserved(_)
    ));
    assert!(cassie.runtime.try_begin_running_query().is_none());
    cancellation.cancel();
    let result = cassie.execute_admitted_pgwire_sql_retaining_controls(
        &operation,
        (sql, sql),
        (&cancellation, Some(admission)),
    );
    let observer = cassie.create_session("root", None);
    let readback = cassie
        .execute_sql(&observer, "SELECT id FROM canceled_admission", vec![])
        .expect("the next independent query can acquire the worker");

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert_eq!(readback.rows(), &[] as &[Vec<Value>]);
    assert_eq!(cassie.runtime.queued_statement_count(), 0);
    assert_eq!(cassie.runtime.snapshot().runtime.running_queries, 0);
}

/// Refs #2070
#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_attribute_query_worker_waits_by_outcome() {
    use std::future::{poll_fn, Future};
    use std::pin::pin;
    use std::task::Poll;

    // Arrange
    let (cassie, session, held) = fixture(&[]);
    let parsed = crate::sql::parse_statement("SELECT 1").expect("statement");
    let canceled = QueryCancellationHandle::new();
    let surviving = QueryCancellationHandle::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("runtime");

    // Act
    let outcomes = runtime.block_on(async {
        let mut first =
            pin!(cassie.prepare_pgwire_query_admission(&session, &parsed.statement, &canceled));
        let mut second =
            pin!(cassie.prepare_pgwire_query_admission(&session, &parsed.statement, &surviving));
        assert!(poll_fn(|cx| Poll::Ready(first.as_mut().poll(cx)))
            .await
            .is_pending());
        assert!(poll_fn(|cx| Poll::Ready(second.as_mut().poll(cx)))
            .await
            .is_pending());
        tokio::time::advance(Duration::from_millis(2)).await;
        canceled.cancel();
        let refused = first.await.expect("canceled admission");
        tokio::time::advance(Duration::from_millis(3)).await;
        drop(held);
        let granted = second.await.expect("queued admission");
        let queued = outcome(&granted.worker);
        drop(granted);
        let immediate = cassie
            .prepare_pgwire_query_admission(&session, &parsed.statement, &surviving)
            .await
            .expect("immediate admission");
        (outcome(&refused.worker), queued, outcome(&immediate.worker))
    });
    let observed = cassie.runtime.snapshot().pgwire.query_worker_admission;

    // Assert
    assert_eq!(outcomes.0, "refused 57014");
    assert_eq!(outcomes.1, "reserved");
    assert_eq!(outcomes.2, "reserved");
    assert_eq!(observed.immediate_grants, 1);
    assert_eq!(observed.queued_grants, 1);
    assert_eq!(observed.queued_grant_elapsed_ns, 5_000_000);
    assert_eq!(observed.queued_cancellations, 1);
    assert_eq!(observed.queued_cancellation_elapsed_ns, 2_000_000);
    assert_eq!(observed.queued_deadlines, 0);
}
