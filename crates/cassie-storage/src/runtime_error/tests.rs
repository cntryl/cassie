use cassie_runtime::{CassieError, StorageRetryKind};

#[test]
fn should_classify_retryable_storage_errors_by_kind() {
    // Arrange
    let errors = [
        crate::native::MidgeError::WriteConflict("overlap".to_string()),
        crate::native::MidgeError::WriteStall(crate::native::WriteStall::new(
            crate::native::WriteStallReason::MemtableMemory,
            "memtable full".to_owned(),
        )),
        crate::native::MidgeError::Fenced("stale epoch".to_string()),
    ];

    // Act
    let kinds = errors
        .into_iter()
        .map(|error| super::midge_error(error).storage_retry_kind())
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        kinds,
        vec![
            Some(StorageRetryKind::WriteConflict),
            Some(StorageRetryKind::WriteStall),
            Some(StorageRetryKind::Fenced),
        ]
    );
    assert_eq!(
        CassieError::Storage("disk".to_string()).storage_retry_kind(),
        None
    );
    assert_eq!(
        CassieError::StorageRetryable("midge write conflict: spoofed".into()).storage_retry_kind(),
        Some(StorageRetryKind::Unavailable)
    );
}

#[test]
fn should_report_native_capacity_refusal_as_a_resource_limit() {
    // Arrange
    let detail = "detached transaction validation requires more than the available capacity";
    let native = crate::native::MidgeError::ResourceLimit(crate::native::ResourceLimit::new(
        crate::native::ResourceLimitReason::Memory,
        detail.to_owned(),
    ));
    let storage = crate::adapter::StorageError::from(native);

    // Act
    let error = CassieError::from(storage);
    let descriptor = error.descriptor();

    // Assert
    assert_eq!(descriptor.sql_state, "54000");
    assert!(descriptor.message.contains(detail));
    assert!(error.storage_retry_kind().is_none());
}

#[test]
fn should_not_retry_a_write_that_a_closing_engine_refused() {
    // Arrange
    let refusal = |reason| {
        crate::native::MidgeError::from(crate::native::WriteStall::new(
            reason,
            "refused".to_owned(),
        ))
    };
    let closing = crate::native::WriteStallReason::ShuttingDown;
    let waiting = crate::native::WriteStallReason::L0Slots;

    // Act
    let retries = [closing, waiting].map(|reason| {
        let native = crate::adapter::StorageError::from(refusal(reason));
        let is_retried = native.storage_retry_kind().is_some();
        (
            is_retried,
            CassieError::from(native).storage_retry_kind().is_some(),
        )
    });

    // Assert
    assert_eq!(retries, [(false, false), (true, true)]);
}
