use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
use cassie_runtime::CassieError;

use super::super::{QueryWorkerPermit, RuntimeState};
use crate::config::CassieRuntimeLimits;

fn limits(max_query_workers: usize) -> CassieRuntimeLimits {
    CassieRuntimeLimits {
        max_query_workers,
        ..CassieRuntimeLimits::default()
    }
}

fn runtime(max_query_workers: usize) -> Arc<RuntimeState> {
    Arc::new(RuntimeState::new(limits(max_query_workers)).expect("query runtime"))
}

fn controls(cancellation: QueryCancellationHandle) -> QueryExecutionControls {
    QueryExecutionControls::with_cancellation(&limits(1), Instant::now(), cancellation)
}

#[test]
fn should_lend_the_worker_to_the_owner_while_a_statement_waits() {
    // Arrange
    let runtime = runtime(1);
    let waiting = runtime.try_begin_running_statement().expect("sole worker");

    // Act
    let mut lent = false;
    let waited = runtime.wait_without_worker(&controls(QueryCancellationHandle::new()), || {
        lent = runtime.try_begin_running_query().is_some();
        Ok(())
    });
    let taken_again = runtime.try_begin_running_query().is_none();
    drop(waiting);

    // Assert
    assert!(waited.is_ok());
    assert!(lent, "the owner must get the worker during the wait");
    assert!(taken_again, "the statement must count again after the wait");
    assert!(runtime.try_begin_running_query().is_some());
}

#[test]
fn should_unwind_a_failed_wait_without_a_worker() {
    // Arrange
    let runtime = runtime(1);
    let waiting = runtime.try_begin_running_statement().expect("sole worker");

    // Act
    let waited = runtime.wait_without_worker(&controls(QueryCancellationHandle::new()), || {
        Err(CassieError::QueryCanceled)
    });
    let next = runtime.try_begin_running_query();
    drop(waiting);

    // Assert
    assert!(matches!(waited, Err(CassieError::QueryCanceled)));
    assert!(next.is_some(), "the failed wait must leave its worker free");
    assert!(
        runtime.try_begin_running_query().is_none(),
        "the end of the failed statement must not free a second worker"
    );
}

#[test]
fn should_stop_queueing_for_a_worker_when_interrupted() {
    // Arrange
    let runtime = runtime(1);
    let busy = runtime.try_begin_running_query().expect("sole worker");
    let cancellation = QueryCancellationHandle::new();
    let canceled = controls(cancellation.clone());
    cancellation.cancel();
    let mut expired = controls(QueryCancellationHandle::new());
    expired.deadline = Some(Instant::now());

    // Act
    let canceled = runtime.reserve_returning_worker(&canceled).err();
    let expired = runtime.reserve_returning_worker(&expired).err();
    drop(busy);

    // Assert
    assert!(matches!(canceled, Some(CassieError::QueryCanceled)));
    assert!(matches!(expired, Some(CassieError::DeadlineExceeded)));
    assert!(
        runtime.try_begin_running_query().is_some(),
        "the freed worker must not go to a statement that left the queue"
    );
}

#[test]
fn should_give_freed_workers_to_returning_statements_by_turns() {
    use std::future::{poll_fn, Future};
    use std::pin::pin;
    use std::task::Poll;

    // Arrange
    let runtime = runtime(1);
    let busy = runtime.try_reserve_query_worker().expect("sole worker");
    let cancellation = QueryCancellationHandle::new();
    let controls = controls(cancellation.clone());
    let handed = || runtime.worker_returns.state.lock().handed.clone();
    let give_back = || drop(QueryWorkerPermit::of_active_worker(Arc::clone(&runtime)));

    // Act
    let turns = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("async runtime")
        .block_on(async {
            let mut new = pin!(runtime.reserve_pgwire_query_worker(&controls, &cancellation));
            let queued = poll_fn(|cx| Poll::Ready(new.as_mut().poll(cx).is_pending())).await;
            assert!(queued, "the new statement must queue");
            runtime.worker_returns.state.lock().returning.extend([7, 8]);
            drop(busy);
            let first = handed();
            give_back();
            let second = handed();
            let new = new.await.expect("the new statement is not interrupted");
            assert!(new.is_some(), "the second worker goes to the new statement");
            drop(new);
            [first, second, handed()]
        });

    // Assert
    assert_eq!(turns, [vec![7], vec![7], vec![7, 8]]);
}

#[test]
fn should_keep_the_worker_limit_while_many_statements_return() {
    // Arrange
    let runtime = runtime(2);
    let running = AtomicU64::new(0);
    let most = AtomicU64::new(0);

    // Act
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let worker = runtime
                    .reserve_returning_worker(&controls(QueryCancellationHandle::new()))
                    .expect("every returning statement gets a worker");
                most.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                std::thread::yield_now();
                running.fetch_sub(1, Ordering::SeqCst);
                drop(worker);
            });
        }
    });

    // Assert
    assert!(most.load(Ordering::SeqCst) <= 2);
    assert_eq!(
        runtime.worker_returns.state.lock().handed,
        Vec::<u64>::new()
    );
    assert_eq!(runtime.active_query_permits.load(Ordering::SeqCst), 0);
}

/// Refs #2073.
#[test]
fn should_not_hand_the_worker_of_an_activity_reader_to_a_statement() {
    // Arrange
    let runtime = runtime(1);
    let busy = runtime.try_reserve_query_worker().expect("sole worker");
    let reader = runtime.try_reserve_activity_reader();
    let second_reader = runtime.try_reserve_activity_reader();
    runtime.worker_returns.state.lock().returning.push_back(7);
    let handed = || runtime.worker_returns.state.lock().handed.clone();

    // Act
    assert!(reader.is_some() && second_reader.is_none());
    drop(reader);
    let after_reader = handed();
    drop(busy);
    let after_statement = handed();

    // Assert
    assert_eq!(after_reader, Vec::<u64>::new());
    assert_eq!(after_statement, [7]);
}
