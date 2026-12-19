use cassie_runtime::{CassieError, StorageRetryKind};

#[test]
fn should_classify_retryable_storage_errors_by_kind() {
    // Arrange
    let errors = [
        crate::native::MidgeError::WriteConflict("overlap".to_string()),
        crate::native::MidgeError::WriteStall("memtable full".to_string()),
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
    let native = crate::native::MidgeError::ResourceLimit(detail.to_owned());
    let storage = crate::adapter::StorageError::from(native);

    // Act
    let error = CassieError::from(storage);
    let descriptor = error.descriptor();

    // Assert
    assert_eq!(descriptor.sql_state, "54000");
    assert!(descriptor.message.contains(detail));
    assert!(error.storage_retry_kind().is_none());
}
