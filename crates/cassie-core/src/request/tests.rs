use super::{
    Interruption, InterruptionError, MemoryBudgetError, RequestCancellation, RequestMemory,
};
use std::time::Instant;

#[test]
fn should_observe_cancellation_through_cloned_request_handle() {
    // Arrange
    let cancellation = RequestCancellation::new();
    let clone = cancellation.clone();
    let interruption = Interruption::new(None, &clone);

    // Act
    cancellation.cancel();

    // Assert
    assert_eq!(interruption.check(), Err(InterruptionError::Canceled));
}

#[test]
fn should_wake_late_subscriber_after_cancellation() {
    // Arrange
    let cancellation = RequestCancellation::new();
    cancellation.cancel();
    // Act
    let mut subscriber = cancellation.subscribe();

    // Assert
    assert!(cancellation.is_canceled());
    assert!(*subscriber.borrow_and_update());
}

#[test]
fn should_observe_explicit_cancellation_after_retiring_an_earlier_rest_timer() {
    // Arrange
    let cancellation = RequestCancellation::new();
    let executing = Interruption::new(None, &cancellation);
    let independent_deadline = Interruption::new(Some(Instant::now()), &cancellation);
    let rendering = executing.after_rest_execution();
    assert!(cancellation.cancel_for_rest_deadline());
    assert_eq!(rendering.check(), Ok(()));

    // Act
    cancellation.cancel();

    // Assert
    assert!(cancellation.canceled_by_rest_deadline());
    assert_eq!(executing.check(), Err(InterruptionError::Canceled));
    assert_eq!(
        independent_deadline.check(),
        Err(InterruptionError::DeadlineExceeded)
    );
    assert_eq!(rendering.check(), Err(InterruptionError::Canceled));
}

#[test]
fn should_transfer_memory_lease_with_same_tracker() {
    // Arrange
    let request = RequestMemory::new(10);
    let first = request.reserve(4).expect("first lease");
    let mut destination = request.reserve(2).expect("destination lease");
    let same_tracker = destination.same_tracker(&first);

    // Act
    destination.absorb(first);
    let transferred = request.current_bytes();
    drop(destination);

    // Assert
    assert_eq!(transferred, 6);
    assert!(same_tracker);
    assert_eq!(request.current_bytes(), 0);
}

#[test]
fn should_account_sibling_reservations_against_shared_budget() {
    // Arrange
    let request = RequestMemory::new(7);
    let first = request.reserve(5).expect("five bytes");

    // Act
    let sibling = first.try_sibling(2).expect("remaining budget");
    let overflow = first
        .try_sibling(1)
        .expect_err("budget should reject one extra byte");
    let peak = request.peak_bytes();
    drop(sibling);

    // Assert
    assert_eq!(
        overflow,
        MemoryBudgetError {
            budget: 7,
            requested: 8
        }
    );
    assert_eq!(request.current_bytes(), 5);
    assert_eq!(peak, 7);
}

#[test]
fn should_keep_shared_memory_charged_until_its_retained_lease_drops() {
    // Arrange
    let shared = RequestMemory::new(12);
    let query = RequestMemory::with_shared_budget(10, &shared);
    let portal = RequestMemory::with_shared_budget(10, &shared);
    let mut retained = query.reserve(7).expect("query fits shared budget");
    let portal_lease = portal.reserve(5).expect("portal fills shared budget");
    drop(query);

    // Act
    let overflow = portal.reserve(1).expect_err("shared allowance is full");
    retained.shrink_to(6);
    let released = portal.reserve(1).expect("one byte was released");

    // Assert
    assert_eq!(
        overflow,
        MemoryBudgetError {
            budget: 12,
            requested: 13
        }
    );
    assert_eq!(shared.current_bytes(), 12);
    assert_eq!(portal.current_bytes(), 6);
    drop((retained, portal_lease, released));
    assert_eq!(shared.current_bytes(), 0);
    assert_eq!(shared.peak_bytes(), 12);
}

#[test]
fn should_count_only_final_budget_refusals_on_the_owning_request() {
    // Arrange
    use super::MemoryDenialObservation;
    use std::sync::Arc;

    let pool = RequestMemory::new(7);
    let request = RequestMemory::with_shared_budget(6, &pool);
    let other = RequestMemory::with_shared_budget(7, &pool);
    let observation = Arc::new(MemoryDenialObservation::default());
    request.observe_denials(&observation);
    let mut lease = request.reserve(4).expect("initial admission");
    let held = other.reserve(3).expect("fill pool");
    let initial = request.budget_refusal_revision();

    // Act
    other.reserve(1).expect_err("unrelated request");
    let unaffected = request.budget_refusal_revision();
    lease.try_grow(1).expect_err("shared refusal");
    let shared = request.budget_refusal_revision();
    drop(held);
    lease.try_grow(2).expect("remaining local allowance");
    let admitted = request.budget_refusal_revision();
    let local = lease.try_sibling(1).expect_err("local refusal");
    let final_revision = request.budget_refusal_revision();

    // Assert
    assert_eq!(initial, unaffected);
    assert_eq!(shared, initial + 1);
    assert_eq!(admitted, shared);
    assert_eq!(final_revision, shared + 1);
    assert_eq!(observation.snapshot().expect("EXPLAIN denial").error, local);
    assert_eq!(other.budget_refusal_revision(), 1);
    assert_eq!(pool.budget_refusal_revision(), 0);
    drop(lease);
    assert_eq!(pool.current_bytes(), 0);
}

#[test]
fn should_exclude_arithmetic_overflow_from_budget_refusals() {
    // Arrange
    use super::RequestMemoryRefusal;

    let pool = RequestMemory::new(usize::MAX);
    let request = RequestMemory::with_shared_budget(usize::MAX, &pool);
    let held = pool.reserve(1).expect("one byte");

    // Act
    let shared = request.reserve_classified(usize::MAX);
    let local = pool.reserve_classified(usize::MAX);
    drop(held);

    // Assert
    assert!(matches!(
        shared,
        Err(RequestMemoryRefusal::ArithmeticOverflow(_))
    ));
    assert!(matches!(
        local,
        Err(RequestMemoryRefusal::ArithmeticOverflow(_))
    ));
    assert_eq!(pool.budget_refusal_revision(), 0);
    assert_eq!(request.budget_refusal_revision(), 0);
    assert_eq!(request.current_bytes(), 0);
    assert_eq!(pool.current_bytes(), 0);
}

#[test]
fn should_leave_reservation_totals_unchanged_on_refused_growth() {
    // Arrange
    let shared = RequestMemory::new(9);
    let first = RequestMemory::with_shared_budget(5, &shared);
    let second = RequestMemory::with_shared_budget(8, &shared);
    let first_lease = first.reserve(4).expect("first owner");
    let mut second_lease = second.reserve(5).expect("second owner");

    // Act
    let local = first.reserve(2).expect_err("local budget exceeded");
    let shared_error = second_lease
        .try_grow(1)
        .expect_err("shared budget exceeded");
    let second_bytes = second_lease.bytes();
    let available = (
        first.current_bytes(),
        second.current_bytes(),
        shared.current_bytes(),
    );
    drop(first_lease);
    second_lease.try_grow(1).expect("shared space released");

    // Assert
    assert_eq!(
        local,
        MemoryBudgetError {
            budget: 5,
            requested: 6
        }
    );
    assert_eq!(
        shared_error,
        MemoryBudgetError {
            budget: 9,
            requested: 10
        }
    );
    assert_eq!(second_bytes, 5);
    assert_eq!(available, (4, 5, 9));
    assert_eq!(shared.current_bytes(), 6);
}

#[test]
fn should_admit_shared_payload_exposure_locally_without_charging_its_storage_twice() {
    // Arrange
    let shared = RequestMemory::new(10);
    let producer = RequestMemory::with_shared_budget(10, &shared);
    let consumer = RequestMemory::with_shared_budget(8, &shared);
    let payload = producer.reserve(7).expect("payload storage");
    let other_shared = RequestMemory::with_shared_budget(8, &RequestMemory::new(10));

    // Act
    let exposure = consumer
        .reserve_shared_exposure(&payload)
        .expect("local allowance")
        .expect("the payload has the same shared owner");
    let header = consumer.reserve(1).expect("exposure header");
    let unrelated = other_shared.reserve_shared_exposure(&payload).unwrap();

    // Assert
    assert_eq!(consumer.current_bytes(), 8);
    assert_eq!(shared.current_bytes(), 8);
    assert!(unrelated.is_none());
    drop((exposure, header));
    assert_eq!(consumer.current_bytes(), 0);
    assert_eq!(shared.current_bytes(), 7);
}

#[test]
fn should_reclaim_optional_owners_only_on_shared_budget_pressure() {
    // Arrange
    use std::sync::{Arc, Mutex};

    let shared = RequestMemory::new(10);
    let producer = RequestMemory::with_shared_budget(10, &shared);
    let cached = Arc::new(Mutex::new(Some(producer.reserve(8).expect("cache lease"))));
    let cache = Arc::downgrade(&cached);
    shared.install_pressure_reclaimer(move || {
        cache.upgrade().is_some_and(|cache| {
            let retired = cache.lock().expect("cache lock").take();
            retired.is_some()
        })
    });
    let small = RequestMemory::with_shared_budget(1, &shared);
    let query = RequestMemory::with_shared_budget(10, &shared);

    // Act
    let denied = small.reserve(2).expect_err("local ceiling stays in force");
    let cached_after_local_refusal = cached.lock().expect("cache lock").is_some();
    let admitted = query.reserve(5).expect("optional storage was reclaimed");

    // Assert
    assert_eq!(
        denied,
        MemoryBudgetError {
            budget: 1,
            requested: 2
        }
    );
    assert!(cached_after_local_refusal);
    assert!(cached.lock().expect("cache lock").is_none());
    assert_eq!(shared.current_bytes(), 5);
    assert_eq!(query.current_bytes(), admitted.bytes());
    assert_eq!(query.budget_refusal_revision(), 0);
}

/// Refs #1864
#[test]
fn should_observe_request_headroom_without_mutating_any_tracker() {
    // Arrange
    use super::MemoryDenialObservation;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let root = RequestMemory::new(10);
    let pool = RequestMemory::with_shared_budget(8, &root);
    let request = RequestMemory::with_shared_budget(6, &pool);
    let trackers = [&request, &pool, &root];
    let observation = Arc::new(MemoryDenialObservation::default());
    request.observe_denials(&observation);
    let calls = Arc::new(AtomicUsize::new(0));
    for tracker in trackers {
        let calls = Arc::clone(&calls);
        tracker.install_pressure_reclaimer(move || {
            calls.fetch_add(1, Ordering::Relaxed);
            false
        });
    }
    let own = request.reserve(3).expect("request bytes");

    // Act
    let local = (request.has_headroom(3), request.has_headroom(4));
    let peer = pool.reserve(4).expect("peer bytes");
    let intermediate = (request.has_headroom(1), request.has_headroom(2));
    drop(peer);
    let other = root.reserve(6).expect("shared bytes");
    let ancestor = (request.has_headroom(1), request.has_headroom(2));
    drop(other);
    let after_release = request.has_headroom(3);

    // Assert
    assert_eq!(local, (true, false));
    assert_eq!(intermediate, (true, false));
    assert_eq!(ancestor, (true, false));
    assert!(after_release);
    assert_eq!(trackers.map(RequestMemory::current_bytes), [3; 3]);
    assert_eq!(trackers.map(RequestMemory::peak_bytes), [3, 7, 9]);
    assert_eq!(trackers.map(RequestMemory::budget_refusal_revision), [0; 3]);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert!(observation.snapshot().is_none());
    drop(own);
}

/// Refs #1875
#[test]
fn should_admit_optional_owners_without_reclaiming_or_recording_a_refusal() {
    // Arrange
    use super::MemoryDenialObservation;
    use std::sync::Arc;

    let shared = RequestMemory::new(10);
    let request = RequestMemory::with_shared_budget(20, &shared);
    let denied = Arc::new(MemoryDenialObservation::default());
    request.observe_denials(&denied);
    shared.install_pressure_reclaimer(|| panic!("optional claim must bypass reclamation"));
    let existing = shared.reserve(6).expect("prior claim");

    // Act
    let refused = request.reserve_optional(5);
    let exact = request.reserve_optional(4).expect("exact admission");
    let peak = request.peak_bytes();

    // Assert
    assert!(refused.is_none());
    assert_eq!(request.budget_refusal_revision(), 0);
    assert!(denied.snapshot().is_none());
    assert_eq!(peak, 4);
    assert_eq!(shared.current_bytes(), 10);
    drop((existing, exact));
    assert_eq!(shared.current_bytes(), 0);
}

/// Refs #1875
#[test]
fn should_reclaim_the_optional_owner_alongside_a_prepared_input() {
    // Arrange
    use std::sync::{Arc, Mutex};

    let request = RequestMemory::new(10);
    let first = Arc::new(Mutex::new(Some(request.reserve(4).unwrap())));
    let second = Arc::new(Mutex::new(Some(request.reserve(5).unwrap())));
    let a = Arc::downgrade(&first);
    let b = Arc::downgrade(&second);
    request.install_pressure_reclaimer(move || {
        a.upgrade()
            .is_some_and(|slot| slot.try_lock().unwrap().take().is_some())
    });
    request.install_optional_reclaimer(move |_| {
        b.upgrade()
            .is_some_and(|slot| slot.try_lock().unwrap().take().is_some())
    });

    // Act
    let admitted = request.reserve(10).expect("both reclaimed");

    // Assert
    assert_eq!(request.current_bytes(), admitted.bytes());
    assert!(first.lock().unwrap().is_none());
    assert!(second.lock().unwrap().is_none());
    assert_eq!(request.budget_refusal_revision(), 0);
}

/// Refs #1875
#[test]
fn should_shrink_local_page_exposure_without_retiring_shared_backing() {
    // Arrange
    let shared = RequestMemory::new(10);
    let producer = RequestMemory::with_shared_budget(10, &shared);
    let consumer = RequestMemory::with_shared_budget(10, &shared);
    let owner = producer.reserve(10).unwrap();
    let mut page = consumer.reserve_shared_exposure(&owner).unwrap().unwrap();

    // Act
    page.shrink_to(4);

    // Assert
    assert_eq!(consumer.current_bytes(), 4);
    assert_eq!(shared.current_bytes(), 10);
    drop((page, owner));
    assert_eq!(consumer.current_bytes(), 0);
    assert_eq!(shared.current_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_reject_overflow_in_an_ancestor_headroom_check() {
    // Arrange
    let root = RequestMemory::new(usize::MAX);
    let query = RequestMemory::with_shared_budget(usize::MAX, &root);
    let held = root.reserve(usize::MAX - 1).expect("root allowance");

    // Act
    let available = (query.has_headroom(1), query.has_headroom(2));

    // Assert
    assert_eq!(available, (true, false));
    assert_eq!(query.peak_bytes(), 0);
    assert_eq!(query.budget_refusal_revision(), 0);
    drop(held);
}

/// Refs #1864
#[test]
fn should_include_pending_local_claims_in_request_headroom() {
    // Arrange
    use std::sync::{mpsc, Mutex};
    use std::time::Duration;

    let root = RequestMemory::new(10);
    let query = RequestMemory::with_shared_budget(10, &root);
    let held = root.reserve(5).expect("partially full parent");
    let (entered, pressure) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    let paused = Mutex::new(paused);
    root.install_pressure_reclaimer(move || {
        entered.send(()).expect("pending claim");
        paused
            .lock()
            .expect("pressure lock")
            .recv()
            .expect("resume");
        false
    });

    // Act
    let pending_query = query.clone();
    let pending = std::thread::spawn(move || pending_query.reserve(6));
    pressure
        .recv_timeout(Duration::from_secs(10))
        .expect("waiting on parent");
    let available = (query.has_headroom(4), query.has_headroom(5));
    let observed = (query.current_bytes(), query.peak_bytes());
    resume.send(()).expect("finish the pending claim");
    let refusal = pending.join().expect("pending worker exits");

    // Assert
    assert_eq!(available, (true, false));
    assert_eq!(observed, (0, 0));
    assert_eq!(refusal.expect_err("full parent").budget, 10);
    assert!(query.has_headroom(5));
    drop(held);
}

#[test]
fn should_exclude_a_provisional_refusal_from_another_lease_peak() {
    // Arrange
    use std::sync::mpsc;
    use std::sync::Mutex;
    use std::time::Duration;

    let shared = RequestMemory::new(10);
    let held = shared.reserve(5).expect("shared space already held");
    let query = RequestMemory::with_shared_budget(20, &shared);
    let (entered, pressure) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    let paused = Mutex::new(paused);
    shared.install_pressure_reclaimer(move || {
        entered.send(()).expect("notify the pressure test");
        let _ = paused.lock().expect("pressure lock").recv();
        false
    });

    // Act
    let pending_query = query.clone();
    let pending = std::thread::spawn(move || pending_query.reserve(6));
    pressure
        .recv_timeout(Duration::from_secs(10))
        .expect("pending parent refusal");
    let accepted = query.reserve(5).expect("remaining shared bytes");
    let current = query.current_bytes();
    let peak = query.peak_bytes();
    resume.send(()).expect("finish the pending refusal");
    let refused = pending.join().expect("pending worker exits");
    drop((accepted, held));

    // Assert
    assert_eq!(current, 5);
    assert_eq!(peak, 5);
    assert_eq!(refused.expect_err("parent remained full").budget, 10);
    assert_eq!(query.current_bytes(), 0);
    assert_eq!(shared.current_bytes(), 0);
}

#[test]
fn should_prioritize_cancellation_over_an_expired_deadline() {
    // Arrange
    let cancellation = RequestCancellation::new();
    cancellation.cancel();
    let interruption = Interruption::new(Some(Instant::now()), &cancellation);

    // Act
    let result = interruption.check();

    // Assert
    assert_eq!(result, Err(InterruptionError::Canceled));
}

#[test]
fn should_report_an_expired_absolute_deadline() {
    // Arrange
    let cancellation = RequestCancellation::new();
    let interruption = Interruption::new(Some(Instant::now()), &cancellation);

    // Act
    let result = interruption.check();

    // Assert
    assert_eq!(result, Err(InterruptionError::DeadlineExceeded));
}

#[test]
fn should_release_each_reservation_after_repeated_request_control_samples() {
    // Arrange
    let memory = RequestMemory::new(128);

    // Act
    for _ in 0..256 {
        let reservation = memory.reserve(128).expect("reservation fits budget");
        drop(reservation);
    }

    // Assert
    assert_eq!(memory.current_bytes(), 0);
    assert_eq!(memory.peak_bytes(), 128);
}

#[test]
fn should_check_cancellation_through_the_request_interruption_control() {
    // Arrange
    let cancellation = RequestCancellation::new();
    let interruption = Interruption::new(None, &cancellation);

    // Act
    cancellation.cancel();
    let result = interruption.check();

    // Assert
    assert_eq!(result, Err(InterruptionError::Canceled));
}

#[test]
fn should_keep_the_existing_lease_when_an_accounted_vector_builder_fails() {
    // Arrange
    use super::accounted::{AccountedVec, AccountingError};

    #[derive(Debug, PartialEq, Eq)]
    struct DecodeFailure;

    impl From<AccountingError> for DecodeFailure {
        fn from(_: AccountingError) -> Self {
            Self
        }
    }

    let budget = 64;
    let memory = super::RequestMemory::new(budget);
    let mut values = AccountedVec::try_new(&memory).expect("empty accounted vector");
    values.try_push_with(0, || 42_u64).expect("existing value");
    let original_bytes = memory.current_bytes();

    // Act
    let failed = values.try_push_with_result(8, || Err(DecodeFailure));
    let (values, lease) = values.into_parts();

    // Assert
    assert_eq!(failed, Err(DecodeFailure));
    assert_eq!(values, [42]);
    assert_eq!(lease.bytes(), original_bytes);
    assert!(lease.belongs_to(&memory));
    assert_eq!(memory.current_bytes(), original_bytes);
    drop(lease);
    assert_eq!(memory.current_bytes(), 0);
}

#[test]
fn should_distinguish_equal_sized_request_memory_refusals() {
    // Arrange
    use super::RequestMemoryRefusal;

    let shared = RequestMemory::new(8);
    let first = RequestMemory::with_shared_budget(8, &shared);
    let second = RequestMemory::with_shared_budget(8, &shared);
    let occupied = first
        .reserve(8)
        .expect("fill the first owner and shared pool");
    let expected = MemoryBudgetError {
        budget: 8,
        requested: 9,
    };

    // Act
    let local = first
        .reserve_classified(1)
        .expect_err("local owner is full");
    let parent = second
        .reserve_classified(1)
        .expect_err("shared pool is full");
    let legacy = second
        .reserve(1)
        .expect_err("ordinary refusal has the original payload");

    // Assert
    assert_eq!(local, RequestMemoryRefusal::LocalLimit(expected));
    assert_eq!(parent, RequestMemoryRefusal::Shared(expected));
    assert_eq!(legacy, expected);
    assert_eq!(second.current_bytes(), 0);
    assert_eq!(second.peak_bytes(), 0);
    drop(occupied);
    assert!(second.reserve(8).is_ok());
}

#[test]
fn should_distinguish_accounting_overflow_from_local_memory_exhaustion() {
    // Arrange
    use super::RequestMemoryRefusal;

    let memory = RequestMemory::new(usize::MAX);
    let _occupied = memory.reserve(1).expect("one charged byte");

    // Act
    let refusal = memory
        .reserve_classified(usize::MAX)
        .expect_err("byte count overflows");

    // Assert
    assert_eq!(
        refusal,
        RequestMemoryRefusal::ArithmeticOverflow(MemoryBudgetError {
            budget: usize::MAX,
            requested: usize::MAX,
        })
    );
    assert_eq!(memory.current_bytes(), 1);
}

#[test]
fn should_keep_the_highest_live_total_as_peak_on_both_levels() {
    // Arrange
    let pool = RequestMemory::new(1_000);
    let query = RequestMemory::with_shared_budget(400, &pool);
    let first = query.reserve(100).expect("first lease");
    let second = query.reserve(50).expect("second lease");
    drop((first, second));
    let lower = query.reserve(120).expect("lower lease");
    let after_lower = (query.peak_bytes(), pool.peak_bytes());

    // Act
    let mut higher = query.reserve(60).expect("higher lease");
    higher.try_grow(30).expect("growth within budget");
    let after_higher = (query.peak_bytes(), pool.peak_bytes());
    drop((lower, higher));

    // Assert
    assert_eq!(after_lower, (150, 150));
    assert_eq!(after_higher, (210, 210));
    assert_eq!((query.current_bytes(), pool.current_bytes()), (0, 0));
    assert_eq!((query.peak_bytes(), pool.peak_bytes()), (210, 210));
}

#[test]
fn should_publish_nested_lease_peaks_only_after_shared_admission() {
    // Arrange
    let root = RequestMemory::new(5);
    // Growth reaches both local limits. The next lease can fit only after rollback.
    let pool = RequestMemory::with_shared_budget(6, &root);
    let request = RequestMemory::with_shared_budget(6, &pool);
    let mut lease = request.reserve(3).expect("initial lease");
    // Act
    let refused = lease.try_grow(3);
    let rollback = [&request, &pool, &root].map(|tracker| {
        (
            tracker.current_bytes(),
            tracker.peak_bytes(),
            tracker.budget_refusal_revision(),
        )
    });
    lease.absorb(lease.try_sibling(2).expect("fill remaining space"));
    lease.shrink_to(4);
    // Assert
    assert_eq!(refused.expect_err("shared refusal").budget, 5);
    assert_eq!(rollback, [(3, 3, 1), (3, 3, 0), (3, 3, 0)]);
    for tracker in [&request, &pool, &root] {
        assert_eq!(tracker.current_bytes(), 4);
        assert_eq!(tracker.peak_bytes(), 5);
    }
    drop(lease);
    for tracker in [&request, &pool, &root] {
        assert_eq!(tracker.current_bytes(), 0);
    }
}

#[test]
fn should_keep_empty_leases_on_the_full_nested_tracker_until_growth() {
    // Arrange
    use super::MemoryDenialObservation;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let root = RequestMemory::new(5);
    let pool = RequestMemory::with_shared_budget(5, &root);
    let request = RequestMemory::with_shared_budget(5, &pool);
    let mut held = request.reserve(5).expect("fill all three budgets");
    let observation = Arc::new(MemoryDenialObservation::default());
    request.observe_denials(&observation);
    let pressure = Arc::new(AtomicUsize::new(0));
    let trackers = [&request, &pool, &root];
    for tracker in trackers {
        let calls = Arc::clone(&pressure);
        tracker.install_pressure_reclaimer(move || {
            calls.fetch_add(1, Ordering::Relaxed);
            false
        });
    }

    // Act
    let mut empty = request.reserve(0).expect("empty owner");
    let sibling = held.try_sibling(0).expect("empty sibling");
    empty.try_grow(0).expect("empty growth");
    let prior_calls = pressure.load(Ordering::Relaxed);
    let prior_denial = observation.snapshot();
    let prior_revisions = trackers.map(RequestMemory::budget_refusal_revision);
    held.shrink_to(4);
    let other = root.reserve(1).expect("fill only the shared budget");
    let refusal = empty.try_grow(1).expect_err("no shared headroom");
    let denied_bytes = empty.bytes();
    drop(other);
    empty.try_grow(1).expect("reuse released space");

    // Assert
    assert!(empty.belongs_to(&request));
    assert!(sibling.same_tracker(&empty));
    assert_eq!((sibling.bytes(), denied_bytes, empty.bytes()), (0, 0, 1));
    assert_eq!(prior_calls, 0);
    assert!(prior_denial.is_none());
    assert_eq!(prior_revisions, [0; 3]);
    assert_eq!(
        refusal,
        MemoryBudgetError {
            budget: 5,
            requested: 6
        }
    );
    assert_eq!(pressure.load(Ordering::Relaxed), 1);
    assert_eq!(
        observation.snapshot().expect("shared denial").error,
        refusal
    );
    assert_eq!(
        trackers.map(RequestMemory::budget_refusal_revision),
        [1, 0, 0]
    );
    assert_eq!(trackers.map(RequestMemory::current_bytes), [5; 3]);
    assert_eq!(trackers.map(RequestMemory::peak_bytes), [5; 3]);
    drop((held, empty, sibling));
    assert_eq!(trackers.map(RequestMemory::current_bytes), [0; 3]);
}

#[test]
fn should_keep_the_tracker_alive_through_an_empty_sibling() {
    // Arrange
    let request = RequestMemory::new(1);
    let tracker = request.downgrade();
    let empty = request.reserve(0).expect("empty owner");

    // Act
    let mut sibling = empty.try_sibling(0).expect("empty sibling");
    drop((empty, request));
    sibling.try_grow(1).expect("the original budget survives");

    // Assert
    assert_eq!(tracker.upgrade().expect("live tracker").current_bytes(), 1);
    drop(sibling);
    assert!(tracker.upgrade().is_none());
}

#[test]
fn should_limit_optional_room_by_the_request_and_its_shared_pool() {
    // Arrange
    let pool = RequestMemory::new(1_600);
    let request = RequestMemory::with_shared_budget(16_000, &pool);

    // Act
    let unused = request.optional_room(16);
    let mut other = pool.reserve(750).expect("other request");
    let nearly_half = request.optional_room(16);
    other.shrink_to(0);
    let _more_than_half = pool.reserve(801).expect("other request");
    let over_half = request.optional_room(16);

    // Assert
    assert_eq!(unused, Some(100));
    assert_eq!(nearly_half, Some(50));
    assert_eq!(over_half, None);
}
