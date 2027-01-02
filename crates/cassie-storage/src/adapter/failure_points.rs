use std::cell::Cell;
use std::sync::OnceLock;

use crate::adapter::CassieError;

static DOCUMENT_WRITE_FAILPOINT_TEST_GUARD: OnceLock<parking_lot::Mutex<()>> = OnceLock::new();

thread_local! {
    static DOCUMENT_WRITE_FAILPOINT: Cell<u8> = const { Cell::new(0) };
    static VECTOR_BATCH_SIZE_OVERRIDE: Cell<usize> = const { Cell::new(0) };
    static DOCUMENT_WRITE_STORAGE_FAILURES_REMAINING: Cell<u8> = const { Cell::new(0) };
    static DOCUMENT_WRITE_STORAGE_FAILURE: Cell<DocumentWriteStorageFailure> =
        const { Cell::new(DocumentWriteStorageFailure::WriteConflict) };
}

/// Storage error injected before a write batch commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum DocumentWriteStorageFailure {
    WriteConflict,
    WriteStall,
    Fenced,
}

impl DocumentWriteStorageFailure {
    fn midge_error(self) -> cntryl_midge::MidgeError {
        match self {
            Self::WriteConflict => {
                cntryl_midge::MidgeError::WriteConflict("injected test conflict".to_string())
            }
            Self::WriteStall => {
                cntryl_midge::MidgeError::WriteStall(cntryl_midge::WriteStall::new(
                    cntryl_midge::WriteStallReason::MemtableMemory,
                    "injected test write stall".to_owned(),
                ))
            }
            Self::Fenced => cntryl_midge::MidgeError::Fenced("injected test fencing".to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum DocumentWriteFailurePoint {
    Row,
    ScalarIndex,
    TimeSeriesIndex,
    NormalizedVector,
    VectorState,
    /// Fails after the vector state manifest transaction committed.
    VectorStatePublished,
}

impl DocumentWriteFailurePoint {
    const fn code(self) -> u8 {
        match self {
            Self::Row => 1,
            Self::ScalarIndex => 2,
            Self::TimeSeriesIndex => 3,
            Self::NormalizedVector => 5,
            Self::VectorState => 6,
            Self::VectorStatePublished => 7,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Row => "row",
            Self::ScalarIndex => "scalar-index",
            Self::TimeSeriesIndex => "time-series-index",
            Self::NormalizedVector => "normalized-vector",
            Self::VectorState => "vector-state",
            Self::VectorStatePublished => "vector-state-published",
        }
    }
}

#[doc(hidden)]
pub fn set_document_write_failure_point(point: Option<DocumentWriteFailurePoint>) {
    DOCUMENT_WRITE_FAILPOINT.with(|failpoint| {
        failpoint.set(point.map_or(0, DocumentWriteFailurePoint::code));
    });
}

#[doc(hidden)]
pub fn document_write_failure_point_test_guard() -> parking_lot::MutexGuard<'static, ()> {
    DOCUMENT_WRITE_FAILPOINT_TEST_GUARD
        .get_or_init(|| parking_lot::Mutex::new(()))
        .lock()
}

pub(crate) fn check_document_write_failure_point(
    point: DocumentWriteFailurePoint,
) -> Result<(), CassieError> {
    let requested = DOCUMENT_WRITE_FAILPOINT.with(|failpoint| {
        if failpoint.get() != point.code() {
            return false;
        }
        failpoint.set(0);
        true
    });
    if !requested {
        return Ok(());
    }

    Err(CassieError::Execution(format!(
        "injected test failure after {} mutation",
        point.label()
    )))
}

#[doc(hidden)]
pub fn set_document_write_conflicts_remaining(remaining: u8) {
    set_document_write_storage_failures(DocumentWriteStorageFailure::WriteConflict, remaining);
}

/// Injects `remaining` storage failures of one kind into this thread's next write-batch commits.
#[doc(hidden)]
pub fn set_document_write_storage_failures(failure: DocumentWriteStorageFailure, remaining: u8) {
    DOCUMENT_WRITE_STORAGE_FAILURE.with(|kind| kind.set(failure));
    DOCUMENT_WRITE_STORAGE_FAILURES_REMAINING.with(|counter| counter.set(remaining));
}

/// Returns how many injected storage failures this thread has not consumed yet.
#[doc(hidden)]
#[must_use]
pub fn document_write_storage_failures_remaining() -> u8 {
    DOCUMENT_WRITE_STORAGE_FAILURES_REMAINING.with(Cell::get)
}

pub(crate) fn check_document_write_storage_failure_injection() -> Result<(), CassieError> {
    let injected = DOCUMENT_WRITE_STORAGE_FAILURES_REMAINING.with(|counter| {
        let remaining = counter.get();
        if remaining == 0 {
            return false;
        }
        counter.set(remaining.saturating_sub(1));
        true
    });
    if injected {
        let failure = DOCUMENT_WRITE_STORAGE_FAILURE.with(Cell::get);
        return Err(CassieError::from(failure.midge_error()));
    }

    Ok(())
}

/// Production row bound for vector staging, sidecar build and sidecar cleanup transactions.
pub(super) const VECTOR_BATCH_SIZE: usize = 5_000;

/// Row bound for vector staging and sidecar transactions on the current thread.
pub(super) fn vector_batch_size() -> usize {
    match VECTOR_BATCH_SIZE_OVERRIDE.with(Cell::get) {
        0 => VECTOR_BATCH_SIZE,
        size => size,
    }
}

/// Lowers the vector batch row bound on the current thread so tests cross a batch boundary
/// with a small fixture. `None` restores the production bound.
#[doc(hidden)]
pub fn set_vector_batch_size_for_tests(size: Option<usize>) {
    VECTOR_BATCH_SIZE_OVERRIDE.with(|override_size| override_size.set(size.unwrap_or(0)));
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::{
        check_document_write_failure_point, set_document_write_failure_point,
        DocumentWriteFailurePoint,
    };
    use crate::adapter::{
        check_index_publication_failure_point, set_index_publication_failure_point,
    };

    #[test]
    fn should_isolate_document_write_failure_points_by_test_thread() {
        // Arrange
        let armed = Arc::new(Barrier::new(2));
        let checked = Arc::new(Barrier::new(2));
        let worker_armed = Arc::clone(&armed);
        let worker_checked = Arc::clone(&checked);
        let worker = std::thread::spawn(move || {
            set_document_write_failure_point(Some(DocumentWriteFailurePoint::TimeSeriesIndex));
            worker_armed.wait();
            worker_checked.wait();
            check_document_write_failure_point(DocumentWriteFailurePoint::TimeSeriesIndex)
        });
        armed.wait();

        // Act
        let unrelated =
            check_document_write_failure_point(DocumentWriteFailurePoint::TimeSeriesIndex);
        checked.wait();
        let injected = worker.join().expect("failpoint worker");

        // Assert
        assert!(unrelated.is_ok());
        assert!(injected
            .expect_err("armed thread should consume its failpoint")
            .to_string()
            .contains("time-series-index"));
    }

    #[test]
    fn should_isolate_index_publication_failure_points_by_test_thread() {
        // Arrange
        let armed = Arc::new(Barrier::new(2));
        let checked = Arc::new(Barrier::new(2));
        let worker_armed = Arc::clone(&armed);
        let worker_checked = Arc::clone(&checked);
        let worker = std::thread::spawn(move || {
            set_index_publication_failure_point(true);
            worker_armed.wait();
            worker_checked.wait();
            check_index_publication_failure_point()
        });
        armed.wait();

        // Act
        let unrelated = check_index_publication_failure_point();
        checked.wait();
        let injected = worker.join().expect("failpoint worker");

        // Assert
        assert!(unrelated.is_ok());
        assert!(injected
            .expect_err("armed thread should consume its failpoint")
            .to_string()
            .contains("index publication"));
    }
}
