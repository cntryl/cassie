//! Cancellations synchronize at the actual controlled write-gate wait.

use std::cell::{Cell, RefCell};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use super::*;
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::NativePublicationControlScope;
use crate::catalog::SequenceMeta;
use cassie_core::request::RequestCancellation;
use cassie_core::types::DataType;

thread_local! {
    static WAITING: RefCell<Option<mpsc::Sender<WaitBoundary>>> = const { RefCell::new(None) };
}

pub(super) fn observe_wait(boundary: WaitBoundary) {
    WAITING.with(|slot| {
        if let Some(sender) = slot.borrow_mut().take() {
            sender.send(boundary).expect("controlled waiting boundary");
        }
    });
}

fn controls(budget: usize, cancellation: RequestCancellation) -> TestRequest {
    TestRequest::without_deadline(budget).using_cancellation(cancellation)
}

/// Refs #2070.
#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_count_implicit_commit_gates_for_each_write_layout() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory engine");
    let names = ["items".to_owned(), "other".to_owned()];

    // Act
    let ((), independent) = crate::adapter::observe_pgwire_worker(|| {
        midge.with_collection_gates(&names, || ());
    });
    let ((), linked) = crate::adapter::observe_pgwire_worker(|| {
        midge.with_collection_write_gates(&names, || ());
    });

    // Assert
    assert_eq!(independent.gates.collection.acquisitions, 2);
    assert_eq!(independent.gates.referential.acquisitions, 0);
    assert_eq!(linked.gates.collection.acquisitions, 2);
    assert_eq!(linked.gates.referential.acquisitions, 1);
}

/// Refs #2070.
#[cfg(feature = "replay-benchmark-observation")]
#[test]
fn should_attribute_gate_acquisitions_to_the_owning_pgwire_worker() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory engine");
    let names = ["items".to_owned(), "other".to_owned()];
    let request = controls(1024 * 1024, RequestCancellation::new());
    let acquire = || {
        midge.with_transaction_write_gates(&names, true, &request.context(), || {
            // The nested call already owns both tables.
            midge.with_transaction_write_gates(&names, true, &request.context(), || {
                Ok::<(), CassieError>(())
            })
        })
    };

    // Act
    let (result, worker) = crate::adapter::observe_pgwire_worker(acquire);
    acquire().unwrap();
    let ((), next) = crate::adapter::observe_pgwire_worker(|| ());

    // Assert
    result.unwrap();
    assert_eq!(worker.gates.collection.acquisitions, 2);
    assert_eq!(worker.gates.referential.acquisitions, 1);
    assert_eq!(worker.gates.data_epoch.acquisitions, 0);
    assert_eq!(worker.gates.publication.acquisitions, 0);
    assert_eq!(next.gates, crate::adapter::WorkerGates::default());
}

#[test]
fn should_cancel_a_commit_while_its_collection_gate_remains_held() {
    // Arrange
    let midge = Arc::new(Midge::new_in_memory("postgres").expect("memory engine"));
    let gate = midge.collection_write_gate("items");
    let held = gate.lock();
    let current = RequestCancellation::new();
    let worker_cancel = current.clone();
    let other = Arc::clone(&midge);
    let (waiting_tx, waiting_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let controls = controls(1024 * 1024, worker_cancel);
        WAITING.with(|slot| slot.replace(Some(waiting_tx)));
        let result = other.with_transaction_write_gates(
            &["items".to_owned()],
            false,
            &controls.context(),
            || Ok::<(), CassieError>(()),
        );
        result_tx
            .send((result, controls.current_query_memory_bytes()))
            .expect("canceled result");
    });

    // Act
    let boundary = waiting_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("actual collection wait");
    current.cancel();
    let (result, retained) = result_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("cancel before gate release");
    drop(held);
    worker.join().expect("controlled worker");

    // Assert
    assert_eq!(boundary, WaitBoundary::Collection);
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert_eq!(retained, 0);
}

/// Refs #2857.
#[test]
fn should_cancel_an_interruptible_wait_for_each_kind_of_gate() {
    for referential in [false, true] {
        // Arrange
        let midge = Arc::new(Midge::new_in_memory("postgres").expect("memory engine"));
        let names = ["items".to_owned(), "other".to_owned()];
        let gate = midge.collection_write_gate("other");
        let held = gate.lock();
        let cancellation = RequestCancellation::new();
        let worker_cancel = cancellation.clone();
        let waiter = Arc::clone(&midge);
        let (waiting_tx, waiting_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let controls = controls(1024 * 1024, worker_cancel);
            let _scope = NativePublicationControlScope::enter(Some(&controls.context()));
            WAITING.with(|slot| slot.replace(Some(waiting_tx)));
            let check = NativePublicationControlScope::check_current;
            let operation = || Ok::<(), CassieError>(());
            let result = if referential {
                waiter.with_collection_write_gates_interruptible(&names, check, operation)
            } else {
                waiter.with_collection_gates_interruptible(&names, check, operation)
            };
            result_tx.send(result).expect("canceled result");
        });

        // Act
        let boundary = waiting_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("actual collection wait");
        cancellation.cancel();
        let result = result_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("cancel before gate release");

        // Assert
        assert_eq!(boundary, WaitBoundary::Collection);
        assert!(matches!(result, Err(CassieError::QueryCanceled)));
        assert!(midge.collection_write_gate("items").try_lock().is_some());
        assert!(midge.referential_write_gate.try_lock().is_some());
        drop(held);
        worker.join().expect("waiting worker");
    }
}

#[test]
fn should_serialize_sequence_cursor_publication_after_the_midge_update() {
    // Arrange
    let midge = Arc::new(Midge::new_in_memory("postgres").expect("memory engine"));
    let name = "public.cursor_publication_order";
    let mut sequence = SequenceMeta::new(name, DataType::BigInt);
    sequence.object_id = 91;
    sequence.is_called = true;
    midge.put_sequence(&sequence).expect("persist sequence");
    let published_cursor = Arc::new(parking_lot::Mutex::new(sequence));

    let (advanced_tx, advanced_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let first_midge = Arc::clone(&midge);
    let first_cursor = Arc::clone(&published_cursor);
    let first_name = name.to_owned();
    let first = std::thread::spawn(move || {
        let query_controls = controls(1024 * 1024, RequestCancellation::new());
        let _query = NativePublicationControlScope::enter(Some(&query_controls.context()));
        first_midge.with_sequence_update_gate(&first_name, || {
            let (_, updated) = first_midge.update_sequence_retrying(&first_name, |metadata| {
                metadata.advance().map_err(Into::into)
            })?;
            advanced_tx
                .send(updated.current_value)
                .expect("signal the durable cursor update");
            resume_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("resume cursor publication");
            *first_cursor.lock() = updated;
            Ok::<(), CassieError>(())
        })
    });

    let first_value = advanced_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("first Midge cursor update");
    let second_midge = Arc::clone(&midge);
    let second_cursor = Arc::clone(&published_cursor);
    let second_name = name.to_owned();
    let (waiting_tx, waiting_rx) = mpsc::channel();
    let second = std::thread::spawn(move || {
        let query_controls = controls(1024 * 1024, RequestCancellation::new());
        WAITING.with(|slot| slot.replace(Some(waiting_tx)));
        let _query = NativePublicationControlScope::enter(Some(&query_controls.context()));
        second_midge.with_sequence_update_gate(&second_name, || {
            let (_, updated) = second_midge.update_sequence_retrying(&second_name, |metadata| {
                metadata.advance().map_err(Into::into)
            })?;
            *second_cursor.lock() = updated;
            Ok::<(), CassieError>(())
        })
    });

    // Act
    let boundary = waiting_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("second update reaches the shared sequence gate");
    resume_tx
        .send(())
        .expect("release first cursor publication");
    let first_result = first.join().expect("first sequence update thread");
    let second_result = second.join().expect("second sequence update thread");

    // Assert
    assert_eq!(first_value, 2);
    assert_eq!(boundary, WaitBoundary::Collection);
    assert!(first_result.is_ok());
    assert!(second_result.is_ok());
    let published = published_cursor.lock();
    let stored = midge
        .get_sequence(name)
        .expect("read stored sequence")
        .expect("stored sequence remains present");
    assert_eq!(published.current_value, 3);
    assert!(published.is_called);
    assert_eq!(stored.current_value, 3);
    assert!(stored.is_called);
}

#[test]
fn should_preserve_rest_cancellation_while_waiting_for_the_referential_gate() {
    // Arrange
    let midge = Arc::new(Midge::new_in_memory("postgres").expect("memory engine"));
    let cancellation = RequestCancellation::new();
    let rest_cancellation = cancellation.clone();
    let (waiting_tx, waiting_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let mut worker = None;

    // Act
    midge.with_collection_write_gates(&[], || {
        let other = Arc::clone(&midge);
        worker = Some(std::thread::spawn(move || {
            let controls = controls(1024 * 1024, RequestCancellation::new());
            let _rest = NativePublicationControlScope::enter_for_rest(
                &rest_cancellation,
                Instant::now() + Duration::from_secs(5),
            );
            WAITING.with(|slot| slot.replace(Some(waiting_tx)));
            let result = other.with_transaction_write_gates(&[], true, &controls.context(), || {
                Ok::<(), CassieError>(())
            });
            result_tx
                .send((result, controls.current_query_memory_bytes()))
                .expect("REST wait result");
        }));
        assert_eq!(
            waiting_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("actual referential wait"),
            WaitBoundary::Referential
        );
        cancellation.cancel();
        let (result, retained) = result_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("cancel before referential release");

        // Assert
        assert!(matches!(result, Err(CassieError::QueryCanceled)));
        assert_eq!(retained, 0);
    });
    worker
        .expect("worker started")
        .join()
        .expect("controlled worker");
}

#[test]
fn should_admit_gate_directories_before_running_the_operation() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory engine");
    let name = ["items".to_owned()];
    let measured = controls(1024 * 1024, RequestCancellation::new());
    midge
        .with_transaction_write_gates(&name, false, &measured.context(), || {
            Ok::<(), CassieError>(())
        })
        .expect("measure directories");
    let peak = measured.peak_query_memory_bytes();
    let below = controls(peak - 1, RequestCancellation::new());
    let exact = controls(peak, RequestCancellation::new());
    let ran = Cell::new(false);

    // Act
    let denied = midge.with_transaction_write_gates(&name, false, &below.context(), || {
        ran.set(true);
        Ok::<(), CassieError>(())
    });
    let admitted = midge
        .with_transaction_write_gates(&name, false, &exact.context(), || Ok::<(), CassieError>(()));

    // Assert
    assert!(matches!(denied, Err(CassieError::ResourceLimit(_))));
    assert!(!ran.get());
    assert!(admitted.is_ok());
    assert_eq!(below.current_query_memory_bytes(), 0);
    assert_eq!(exact.current_query_memory_bytes(), 0);
}
