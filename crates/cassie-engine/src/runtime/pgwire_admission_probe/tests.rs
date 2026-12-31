use super::{
    measure_feedback_lock, AdmissionProbe, AdmissionSample, FeedbackLock, OBSERVED_REQUESTS,
};

const PIDS: [i32; 8] = [12, 16, 18, 23, 30, 42, 54, 73];

/// Refs #1874
#[test]
fn should_keep_an_idle_observation_handle_pointer_sized() {
    // Arrange
    let probe = AdmissionProbe::default();

    // Act
    let observation = probe.begin(|| panic!("idle probe resolved the backend PID"));

    // Assert
    assert!(observation.is_none());
    assert_eq!(
        std::mem::size_of_val(&observation),
        std::mem::size_of::<usize>()
    );
}

/// Refs #1874
#[test]
fn should_record_ordinals_for_registered_backends() {
    // Arrange
    let probe = AdmissionProbe::default();
    let capture = probe.arm(PIDS).expect("arm capture");

    // Act
    let unregistered = probe.begin(|| 99);
    for pid in [PIDS[0], PIDS[1], PIDS[0]] {
        let mut request = probe.begin(|| pid).expect("registered backend");
        request.admitted(AdmissionSample {
            queued: false,
            wait_ns: 0,
            rewaits: 0,
        });
        drop(request);
    }
    let receipt = capture.finish().expect("finished capture");

    // Assert
    assert_eq!(unregistered.map(|_| ()), None);
    assert_eq!(receipt.backends[0].backend_pid, PIDS[0]);
    assert_eq!(receipt.backends[0].requests[0].ordinal, 1);
    assert_eq!(receipt.backends[0].requests[1].ordinal, 2);
    assert_eq!(receipt.backends[1].requests[0].ordinal, 1);
    assert_eq!(receipt.backends[0].requests[0].worker.map(|_| ()), None);
    assert_eq!(probe.begin(|| PIDS[0]).map(|_| ()), None);
}

/// Refs #1874
#[test]
fn should_bound_recorded_requests_per_backend() {
    // Arrange
    let probe = AdmissionProbe::default();
    let capture = probe.arm(PIDS).expect("arm capture");

    // Act
    for _ in 0..=OBSERVED_REQUESTS {
        drop(probe.begin(|| PIDS[0]).expect("registered backend"));
    }
    let receipt = capture.finish().expect("finished capture");

    // Assert
    assert_eq!(receipt.backends[0].requests.len(), OBSERVED_REQUESTS);
    assert!(receipt.overflowed);
}

/// Refs #1874
#[test]
fn should_scope_feedback_acquisitions_to_the_observed_worker() {
    // Arrange
    let probe = AdmissionProbe::default();
    let capture = probe.arm(PIDS).expect("arm capture");
    let feedback = parking_lot::Mutex::new(());
    let acquire = || measure_feedback_lock(FeedbackLock::RuntimeLookup, || feedback.lock());
    let request = probe.begin(|| PIDS[0]).expect("registered backend");

    // Act
    drop(acquire());
    let worker = request.enter_worker();
    drop(acquire());
    drop(worker);
    drop(acquire());
    let receipt = capture.finish().expect("finished capture");

    // Assert
    let worker = receipt.backends[0].requests[0]
        .worker
        .expect("worker timing");
    assert_eq!(worker.feedback.runtime_lookup.acquisitions, 1);
    assert_eq!(worker.feedback.runtime_mutation.acquisitions, 0);
    assert_eq!(worker.feedback.pending.acquisitions, 0);
}

/// Refs #1874
#[test]
fn should_count_a_notified_retry_that_finds_no_worker() {
    use std::future::{poll_fn, Future};
    use std::pin::pin;
    use std::sync::Arc;
    use std::task::Poll;
    use std::time::Instant;

    use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};

    use super::RuntimeState;
    use crate::config::CassieRuntimeLimits;

    // Arrange
    let limits = CassieRuntimeLimits {
        max_query_workers: 1,
        query_timeout_ms: 0,
        ..CassieRuntimeLimits::default()
    };
    let runtime = Arc::new(RuntimeState::new(limits.clone()).expect("runtime limits"));
    let capture = runtime.pgwire_admission_probe.arm(PIDS).expect("capture");
    let held = runtime.try_reserve_query_worker().expect("sole permit");
    let cancellation = QueryCancellationHandle::new();
    let controls =
        QueryExecutionControls::with_cancellation(&limits, Instant::now(), cancellation.clone());
    let mut watched = runtime
        .pgwire_admission_probe
        .begin(|| PIDS[0])
        .expect("registered backend");

    // Act
    let pending = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("async runtime")
        .block_on(async {
            let mut admission = pin!(runtime.reserve_pgwire_query_worker_observed(
                &controls,
                &cancellation,
                Some(watched.as_mut()),
            ));
            let initial = poll_fn(|cx| Poll::Ready(admission.as_mut().poll(cx))).await;
            runtime.query_permit_released.notify_waiters();
            let retried = poll_fn(|cx| Poll::Ready(admission.as_mut().poll(cx))).await;
            drop(held);
            let permit = admission.await.expect("reservation").expect("permit");
            drop(permit);
            (initial.is_pending(), retried.is_pending())
        });
    drop(watched);
    let receipt = capture.finish().expect("finished capture");

    // Assert
    assert_eq!(pending, (true, true));
    let admission = receipt.backends[0].requests[0]
        .admission
        .expect("admission timing");
    assert!(admission.queued);
    assert_eq!(admission.rewaits, 1);
    assert_eq!(runtime.current_query_worker_permits(), 0);
    assert_eq!(runtime.queued_statement_count(), 0);
}
