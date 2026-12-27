//! Stable metric labels for query failures.

use crate::CassieError;

#[must_use]
pub fn error_class(error: &CassieError) -> &'static str {
    match error {
        CassieError::CollectionNotFound(_) => "collection_not_found",
        CassieError::NotNullViolation { .. } => "not_null_violation",
        CassieError::UniqueViolation { .. } => "unique_violation",
        CassieError::Diagnostic(error) if error.sql_state == "23505" => "unique_violation",
        CassieError::Diagnostic(error) if matches!(error.sql_state, "23001" | "23503") => {
            "foreign_key_violation"
        }
        CassieError::CheckViolation { .. } => "check_violation",
        CassieError::ForeignKeyViolation { .. } => "foreign_key_violation",
        CassieError::ArrayInput(_) => "array_input",
        CassieError::NullArrayElement => "null_array_element",
        CassieError::CardinalityViolation(_) => "cardinality_violation",
        CassieError::Parse(_) => "parse",
        CassieError::InvalidQuery(_) => "invalid_query",
        CassieError::UndefinedColumn(_) => "undefined_column",
        CassieError::DeferredCorrelatedResolution { .. } => "deferred_correlated_resolution",
        CassieError::AmbiguousColumn(_) => "ambiguous_column",
        CassieError::Planner(_) => "planner",
        CassieError::Execution(_)
        | CassieError::FloatInput(_)
        | CassieError::BooleanInput(_)
        | CassieError::IntegerBytea(_)
        | CassieError::SizeInput(_)
        | CassieError::AmbiguousFunction(_)
        | CassieError::ByteaIndex { .. }
        | CassieError::ByteaInput(_)
        | CassieError::ObjectIdentifier(_)
        | CassieError::TypeInput(_)
        | CassieError::OwnedNumericLiteral(_)
        | CassieError::Sequence(_)
        | CassieError::Diagnostic(_)
        | CassieError::SessionObject(_) => "execution",
        CassieError::Transaction { .. } => "transaction",
        CassieError::DeadlineExceeded
        | CassieError::CopyWritePressureDeadlineExceeded
        | CassieError::ExplainReportDeadlineExceeded
        | CassieError::RestDeadlineExceeded => "deadline_exceeded",
        CassieError::QueryCanceled | CassieError::RestResponseCanceled => "query_canceled",
        CassieError::ResourceLimit(_) | CassieError::HeapDecodeMemoryBudget { .. } => {
            "resource_limit"
        }
        CassieError::Configuration(_) => "configuration",
        CassieError::InvalidVector(_) => "invalid_vector",
        CassieError::InvalidEmbedding(_) => "invalid_embedding",
        CassieError::InvalidParameterValue(_) => "invalid_parameter_value",
        CassieError::EmbeddingUnavailable(_) => "embedding_unavailable",
        CassieError::Unauthorized => "unauthorized",
        CassieError::AuthenticationRateLimited => "authentication_rate_limited",
        CassieError::InsufficientPrivilege => "insufficient_privilege",
        CassieError::CatalogObjectNotFound { .. } => "catalog_object_not_found",
        CassieError::CatalogObjectAlreadyExists { .. } => "catalog_object_already_exists",
        CassieError::AmbiguousRelation(_) => "ambiguous_relation",
        CassieError::NotFound(_) => "not_found",
        CassieError::Unsupported(_) => "unsupported",
        CassieError::Storage(_) => "storage",
        CassieError::StorageBootstrap(_) => "storage_bootstrap",
        CassieError::StorageMissingFamily(_) => "storage_missing_family",
        CassieError::StorageRetryable(_) => "storage_retryable",
    }
}
