//! Conversion of storage failures into the shared query error.

use cassie_runtime::CassieError;

const STORAGE_WRITE_CONFLICT_PREFIX: &str = "midge write conflict: ";
const STORAGE_WRITE_STALL_PREFIX: &str = "midge write stalled: ";
const STORAGE_FENCED_PREFIX: &str = "midge fenced: ";

impl From<crate::adapter::AdapterCommitError> for CassieError {
    fn from(error: crate::adapter::AdapterCommitError) -> Self {
        crate::StorageError::from(error).into()
    }
}

impl From<crate::adapter::AdapterMutationError> for CassieError {
    fn from(error: crate::adapter::AdapterMutationError) -> Self {
        crate::StorageError::from(error).into()
    }
}

impl From<crate::StorageError> for CassieError {
    fn from(error: crate::StorageError) -> Self {
        use crate::StorageError;

        match error {
            StorageError::Native(error) => midge_error(error),
            StorageError::Codec(error) => Self::from(error),
            StorageError::Parse(message) => Self::Parse(message),
            StorageError::Execution(message) => Self::Execution(message),
            StorageError::InvalidQuery(message) => Self::InvalidQuery(message),
            StorageError::InvalidParameterValue(message) => Self::InvalidParameterValue(message),
            StorageError::LegacyJsonbIndex(name) => cassie_runtime::DiagnosticError::new(
                "55000",
                format!("JSONB index '{name}' uses legacy keys; REINDEX it before writing"),
            )
            .into(),
            StorageError::Unsupported(message) | StorageError::UnsupportedIndexValue(message) => {
                Self::Unsupported(message)
            }
            StorageError::InvalidVector(message) => Self::InvalidVector(message),
            StorageError::ResourceLimit(message) => Self::ResourceLimit(message),
            StorageError::HeapDecodeMemoryBudget { requested, budget } => {
                Self::HeapDecodeMemoryBudget { requested, budget }
            }
            StorageError::QueryCanceled => Self::QueryCanceled,
            StorageError::Sequence(error) => Self::Sequence(error),
            StorageError::DeadlineExceeded => Self::DeadlineExceeded,
            StorageError::CopyWritePressureDeadlineExceeded => {
                Self::CopyWritePressureDeadlineExceeded
            }
            StorageError::RestDeadlineExceeded => Self::RestDeadlineExceeded,
            StorageError::CollectionNotFound(name) => Self::CollectionNotFound(name),
            StorageError::NotFound(message) => Self::NotFound(message),
            StorageError::Storage(message) => Self::Storage(message),
            StorageError::StorageBootstrap(message) => Self::StorageBootstrap(message),
            StorageError::StorageMissingFamily(message) => Self::StorageMissingFamily(message),
            StorageError::OutcomeUnknown(message) | StorageError::RecoveryRequired(message) => {
                Self::Storage(message)
            }
            StorageError::StorageRetryable(error) => Self::StorageRetryable(
                cassie_runtime::RetryableStorageError::new(error.kind().into(), error.to_string()),
            ),
            StorageError::CatalogObjectNotFound { kind, name } => Self::CatalogObjectNotFound {
                kind: kind.into(),
                name,
            },
            StorageError::CatalogObjectAlreadyExists { kind, name } => {
                Self::CatalogObjectAlreadyExists {
                    kind: kind.into(),
                    name,
                }
            }
            StorageError::UniqueViolation {
                table,
                column,
                constraint,
                detail,
            } => Self::UniqueViolation {
                table,
                column,
                constraint,
                detail,
            },
            StorageError::Transaction { kind, message } => Self::Transaction {
                kind: kind.into(),
                message,
            },
            StorageError::Diagnostic {
                sql_state,
                message,
                detail,
                hint,
            } => {
                let mut diagnostic = cassie_runtime::DiagnosticError::new(sql_state, message);
                if let Some(detail) = detail {
                    diagnostic = diagnostic.with_detail(detail);
                }
                if let Some(hint) = hint {
                    diagnostic = diagnostic.with_hint(hint);
                }
                Self::from(diagnostic)
            }
            StorageError::EngineCallback(error) => match error.downcast::<CassieError>() {
                Ok(error) => *error,
                Err(error) => Self::Execution(error.to_string()),
            },
        }
    }
}

impl From<crate::adapter::error::CatalogObjectKind> for cassie_runtime::CatalogObjectKind {
    fn from(kind: crate::adapter::error::CatalogObjectKind) -> Self {
        match kind {
            crate::adapter::error::CatalogObjectKind::Database => Self::Database,
            crate::adapter::error::CatalogObjectKind::Relation => Self::Relation,
            crate::adapter::error::CatalogObjectKind::Schema => Self::Schema,
            crate::adapter::error::CatalogObjectKind::Index => Self::Index,
            crate::adapter::error::CatalogObjectKind::View => Self::View,
            crate::adapter::error::CatalogObjectKind::Role => Self::Role,
            crate::adapter::error::CatalogObjectKind::Sequence => Self::Sequence,
            crate::adapter::error::CatalogObjectKind::Rollup => Self::Rollup,
            crate::adapter::error::CatalogObjectKind::RetentionPolicy => Self::RetentionPolicy,
            crate::adapter::error::CatalogObjectKind::ProjectionVersion => Self::ProjectionVersion,
        }
    }
}

impl From<crate::adapter::error::TransactionErrorKind>
    for cassie_runtime::error::TransactionErrorKind
{
    fn from(kind: crate::adapter::error::TransactionErrorKind) -> Self {
        match kind {
            crate::adapter::error::TransactionErrorKind::InvalidState => Self::InvalidState,
            crate::adapter::error::TransactionErrorKind::ActiveTransaction => {
                Self::ActiveTransaction
            }
            crate::adapter::error::TransactionErrorKind::NoActiveTransaction => {
                Self::NoActiveTransaction
            }
            crate::adapter::error::TransactionErrorKind::FailedTransaction => {
                Self::FailedTransaction
            }
            crate::adapter::error::TransactionErrorKind::ReadOnlyTransaction => {
                Self::ReadOnlyTransaction
            }
            crate::adapter::error::TransactionErrorKind::InvalidSavepoint => Self::InvalidSavepoint,
            crate::adapter::error::TransactionErrorKind::SerializationFailure => {
                Self::SerializationFailure
            }
            crate::adapter::error::TransactionErrorKind::DeadlockDetected => Self::DeadlockDetected,
            crate::adapter::error::TransactionErrorKind::LockNotAvailable => Self::LockNotAvailable,
        }
    }
}

impl From<crate::adapter::error::StorageRetryKind> for cassie_runtime::StorageRetryKind {
    fn from(kind: crate::adapter::error::StorageRetryKind) -> Self {
        match kind {
            crate::adapter::error::StorageRetryKind::WriteConflict => Self::WriteConflict,
            crate::adapter::error::StorageRetryKind::WriteStall => Self::WriteStall,
            crate::adapter::error::StorageRetryKind::Fenced => Self::Fenced,
            crate::adapter::error::StorageRetryKind::Unavailable => Self::Unavailable,
        }
    }
}

impl From<crate::StorageCodecError> for CassieError {
    fn from(error: crate::StorageCodecError) -> Self {
        match error {
            crate::StorageCodecError::InvalidEncoding(message) => Self::Parse(message),
            crate::StorageCodecError::UnsupportedValue(message) => Self::Unsupported(message),
            crate::StorageCodecError::InvalidValue(message) => Self::InvalidVector(message),
        }
    }
}

impl From<crate::row_blob::RowSchemaError> for CassieError {
    fn from(error: crate::row_blob::RowSchemaError) -> Self {
        Self::Unsupported(error.to_string())
    }
}

/// Converts a native Midge failure into the query error, preserving retry kinds.
#[must_use]
pub fn midge_error(value: crate::native::MidgeError) -> CassieError {
    let message = value.to_string();
    match value {
        crate::native::MidgeError::OutcomeUnknown(detail) => CassieError::Storage(format!(
            "midge write outcome unknown: {detail}; reconcile the transaction after recovery before retrying"
        )),
        crate::native::MidgeError::WriteStall(stall) if stall.reason().can_clear() => CassieError::storage_retryable(
            cassie_runtime::StorageRetryKind::WriteStall,
            STORAGE_WRITE_STALL_PREFIX,
            stall.message(),
        ),
        crate::native::MidgeError::Fenced(message) => CassieError::storage_retryable(
            cassie_runtime::StorageRetryKind::Fenced,
            STORAGE_FENCED_PREFIX,
            &message,
        ),
        crate::native::MidgeError::NotFound => {
            CassieError::StorageMissingFamily("midge key not found".to_string())
        }
        crate::native::MidgeError::InvalidArgument(message) => {
            if message.to_ascii_lowercase().contains("does not exist") {
                CassieError::StorageMissingFamily(format!(
                    "midge family missing or invalid argument: {message}"
                ))
            } else {
                CassieError::Storage(message)
            }
        }
        crate::native::MidgeError::WriteConflict(_) => {
            CassieError::storage_retryable(
                cassie_runtime::StorageRetryKind::WriteConflict,
                STORAGE_WRITE_CONFLICT_PREFIX,
                &message,
            )
        }
        crate::native::MidgeError::ResourceLimit(detail) => {
            CassieError::ResourceLimit(detail.to_string())
        }
        _ => CassieError::Storage(message),
    }
}

#[cfg(test)]
mod tests;
