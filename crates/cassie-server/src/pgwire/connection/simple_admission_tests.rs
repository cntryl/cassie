use std::future::{poll_fn, Future};
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use super::{run_batch, Arc, Cassie, SessionState};
use crate::app::CassieSession;
use crate::config::CassieRuntimeConfig;

fn staged_transaction_fixture() -> (Arc<Cassie>, CassieSession, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.max_query_workers = 1;
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config).expect("memory Cassie"));
    cassie.startup().expect("startup");
    let completing = cassie.create_session("root", None);
    let waiting = cassie.create_session("root", None);
    cassie
        .execute_sql(&completing, "CREATE TABLE startup_rows (id INT)", vec![])
        .expect("startup table");
    completing
        .begin_transaction(None)
        .expect("begin owner's transaction");
    cassie
        .execute_sql(&completing, "INSERT INTO startup_rows VALUES (7)", vec![])
        .expect("stage owner's row");
    (cassie, completing, waiting)
}

#[test]
fn should_finish_open_transaction_while_other_pgwire_work_waits_for_capacity() {
    // Arrange
    let (cassie, completing, waiting) = staged_transaction_fixture();
    let runtime = cassie.runtime();
    let held = runtime
        .try_begin_running_query()
        .expect("hold sole query permit");
    let mut completing_wire = SessionState::new(&runtime.limits());
    completing_wire.backend_registration = Some(runtime.register_pgwire_backend());
    let mut waiting_wire = SessionState::new(&runtime.limits());
    waiting_wire.backend_registration = Some(runtime.register_pgwire_backend());
    let read = "SELECT 7";
    let commit = "COMMIT";
    let read_statement = cassie
        .parse_statement_for_session(Some(&waiting), read)
        .expect("parse read");
    let commit_statement = cassie
        .parse_statement_for_session(Some(&completing), commit)
        .expect("parse commit");
    let worker_starts = || {
        runtime
            .snapshot()
            .pgwire
            .blocking_started_total
            .get("pgwire_simple_query")
            .copied()
            .unwrap_or(0)
    };
    let initial = worker_starts();
    let mut read_frames = Vec::new();
    let mut commit_frames = Vec::new();

    // Act
    let (before_commit, before_release) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let mut read_request = pin!(run_batch(
                Arc::clone(&cassie),
                runtime,
                &mut read_frames,
                &mut waiting_wire,
                &waiting,
                (vec![read.to_owned()], read.to_owned(), None),
                vec![read_statement],
            ));
            let read_first =
                poll_fn(|context| Poll::Ready(read_request.as_mut().poll(context))).await;
            let before_commit = worker_starts() - initial;
            let mut commit_request = pin!(run_batch(
                Arc::clone(&cassie),
                runtime,
                &mut commit_frames,
                &mut completing_wire,
                &completing,
                (vec![commit.to_owned()], commit.to_owned(), None),
                vec![commit_statement],
            ));
            let commit_first =
                poll_fn(|context| Poll::Ready(commit_request.as_mut().poll(context))).await;
            let before_release = worker_starts() - initial;
            drop(held);
            let (read_result, commit_result) =
                tokio::time::timeout(Duration::from_secs(5), async {
                    tokio::join!(
                        async {
                            match read_first {
                                Poll::Pending => read_request.await,
                                Poll::Ready(result) => result,
                            }
                        },
                        async {
                            match commit_first {
                                Poll::Pending => commit_request.await,
                                Poll::Ready(result) => result,
                            }
                        },
                    )
                })
                .await
                .expect("statement hang guard");
            assert!(commit_result.is_ok());
            assert!(read_result.is_ok());
            (before_commit, before_release)
        });

    // Assert
    assert_eq!(before_commit, 0);
    assert_eq!(before_release, 1);
    assert!(commit_frames.windows(7).any(|bytes| bytes == b"COMMIT\0"));
    assert!(read_frames
        .windows(12)
        .any(|bytes| bytes == b"D\0\0\0\x0b\0\x01\0\0\0\x017"));
    assert!(!completing.is_transaction_active());
    assert_eq!(runtime.snapshot().runtime.running_queries, 0);
}

#[test]
fn should_roll_back_a_canceled_later_simple_statement_before_ready() {
    // Arrange
    let mut config = CassieRuntimeConfig::default();
    config.limits.max_query_workers = 1;
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config).expect("memory Cassie"));
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    let runtime = cassie.runtime();
    let held = runtime
        .try_begin_running_query()
        .expect("hold sole query permit");
    let mut state = SessionState::new(&runtime.limits());
    state.backend_registration = Some(runtime.register_pgwire_backend());
    let rollback = cassie
        .parse_statement_for_session(Some(&session), "ROLLBACK")
        .expect("parse rollback");
    let select = cassie
        .parse_statement_for_session(Some(&session), "SELECT 5")
        .expect("parse later select");
    let mut frames = Vec::new();

    // Act
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let mut request = pin!(run_batch(
                Arc::clone(&cassie),
                runtime,
                &mut frames,
                &mut state,
                &session,
                (
                    vec!["ROLLBACK".to_owned(), "SELECT 5".to_owned()],
                    "ROLLBACK; SELECT 5".to_owned(),
                    None,
                ),
                vec![rollback, select],
            ));
            let queued = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let polled =
                        poll_fn(|context| Poll::Ready(request.as_mut().poll(context))).await;
                    if polled.is_ready() {
                        return false;
                    }
                    if runtime.queued_statement_count() == 1 {
                        return true;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("later statement wait");
            assert!(queued, "the later statement should wait for the sole worker");
            let registration = state.backend_registration.as_ref().expect("backend registration");
            assert!(runtime.cancel_pgwire_backend(
                registration.process_id(),
                registration.secret_key()
            ));
            let (operation, active) = tokio::time::timeout(Duration::from_secs(5), request)
                .await
                .expect("canceled batch hang guard")
                .expect("batch result");
            super::super::transactions::finish_query(
                Arc::clone(&cassie),
                runtime,
                &mut frames,
                &mut state,
                &operation,
                active,
            )
            .await
            .expect("ReadyForQuery");
        });

    // Assert
    assert_eq!(
        frames
            .windows(7)
            .filter(|window| *window == &b"C57014\0"[..])
            .count(),
        1
    );
    assert!(!frames
        .windows(7)
        .any(|window| window == b"C25000\0"));
    assert!(frames.ends_with(&[
        b'Z',
        0,
        0,
        0,
        5,
        b'I',
    ]));
    assert!(!session.is_transaction_active());
    assert!(!session.is_transaction_failed());
    drop(held);
}
