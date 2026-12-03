use super::{trace_owner_matches, Cassie};
use crate::app::FailureAuthority;
use crate::config::CassieRuntimeConfig;
use std::sync::{atomic::AtomicBool, mpsc, Arc};
use std::time::Duration;

#[test]
fn should_wait_for_a_contended_portal_trace_owner_without_capturing_execution() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("tester", None);
    session.begin_transaction(None).unwrap();
    let owner = FailureAuthority::capture(&session).identity().unwrap();
    let operation = session.with_new_wire_operation();
    let (entered, acquired) = mpsc::sync_channel(1);
    let (release, retain) = mpsc::sync_channel(1);
    let locker = std::thread::spawn(move || {
        session.hold_transaction_for_test(&entered, &retain, Arc::new(AtomicBool::new(false)));
    });
    let guard = Duration::from_secs(5);
    acquired.recv_timeout(guard).unwrap();
    let (polled, first_poll) = mpsc::sync_channel(1);

    // Act
    let check = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let observation = trace_owner_matches(&operation, owner);
                tokio::pin!(observation);
                let early = tokio::select! {
                    biased;
                    result = &mut observation => Some(result),
                    () = std::future::ready(()) => None,
                };
                polled.send(early.is_none()).unwrap();
                let matches = if let Some(result) = early {
                    result
                } else {
                    observation.await
                };
                let captured = operation.operation_failure_authority().unwrap().identity();
                (matches, captured)
            })
    });
    let yielded = first_poll.recv_timeout(guard);
    release.send(()).unwrap();
    locker.join().unwrap();
    let (matches, captured) = check.join().unwrap();

    // Assert
    assert!(yielded.expect("owner observation yielded while the lock was held"));
    assert!(matches);
    assert!(captured.is_none());
}
