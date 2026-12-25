//! Engine hooks around the storage-owned Midge adapter.

#[cfg(test)]
#[path = "adapter/column_batch_boolean_source_tests.rs"]
mod column_batch_boolean_source_tests;
#[cfg(test)]
#[path = "adapter/column_vector_equivalence_tests.rs"]
mod column_vector_equivalence_tests;
#[cfg(test)]
#[path = "adapter/copy_identity_tests.rs"]
mod copy_identity_tests;
#[cfg(test)]
#[path = "adapter/index_publication_tests.rs"]
mod index_publication_tests;
#[cfg(test)]
#[path = "adapter/legacy_graph_state_tests.rs"]
mod legacy_graph_state_tests;
#[cfg(test)]
#[path = "adapter/native_memory_tests.rs"]
mod native_memory_tests;
#[cfg(test)]
#[path = "adapter/unique_constraint_publication_tests.rs"]
mod unique_constraint_publication_tests;

use cassie_storage::adapter::QueryStorageRequest;
use std::cell::RefCell;

thread_local! {
    static CURRENT_ENGINE_QUERY_CONTROLS: RefCell<Option<cassie_runtime::controls::QueryExecutionControls>> = const { RefCell::new(None) };
}

/// Engine compatibility scope that installs the same request authority in the
/// Engine and the concrete storage publication coordinator.
#[doc(hidden)]
pub struct PublicationControlScope {
    previous: Option<cassie_runtime::controls::QueryExecutionControls>,
    restore_engine_controls: bool,
    _storage: cassie_storage::adapter::NativePublicationControlScope,
}

impl PublicationControlScope {
    pub(crate) fn check_interruption(
        controls: &cassie_runtime::controls::QueryExecutionControls,
    ) -> Result<(), cassie_runtime::CassieError> {
        if let Some(current) = Self::current_query_controls() {
            current.check_interruption()?;
        }
        cassie_storage::adapter::NativePublicationControlScope::check_current()
            .map_err(cassie_runtime::CassieError::from)?;
        controls.check_interruption()
    }

    pub(crate) fn for_request(
        limits: &crate::config::CassieRuntimeLimits,
        cancellation: Option<&cassie_runtime::controls::QueryCancellationHandle>,
    ) -> Self {
        if let Some(controls) = Self::current_query_controls() {
            return Self::enter(Some(&controls));
        }
        let controls = cassie_runtime::controls::QueryExecutionControls::with_cancellation(
            limits,
            std::time::Instant::now(),
            cancellation.cloned().unwrap_or_default(),
        );
        Self::enter(Some(&controls))
    }

    #[doc(hidden)]
    #[must_use]
    pub fn enter_for_rest(
        cancellation: &cassie_runtime::controls::QueryCancellationHandle,
        deadline: std::time::Instant,
    ) -> Self {
        Self {
            previous: None,
            restore_engine_controls: false,
            _storage: cassie_storage::adapter::NativePublicationControlScope::enter_for_rest(
                cancellation.request_cancellation(),
                deadline,
            ),
        }
    }

    pub(crate) fn enter_for_replay(
        cancellation: &cassie_runtime::controls::QueryCancellationHandle,
    ) -> Self {
        Self {
            previous: None,
            restore_engine_controls: false,
            _storage: cassie_storage::adapter::NativePublicationControlScope::enter_for_replay(
                cancellation.request_cancellation(),
            ),
        }
    }

    pub(crate) fn check_current() -> Result<(), cassie_runtime::CassieError> {
        if let Some(controls) = Self::current_query_controls() {
            controls.check_interruption()?;
        }
        cassie_storage::adapter::NativePublicationControlScope::check_current().map_err(Into::into)
    }

    #[doc(hidden)]
    #[must_use]
    pub fn current_query_controls() -> Option<cassie_runtime::controls::QueryExecutionControls> {
        CURRENT_ENGINE_QUERY_CONTROLS.with(|current| current.borrow().clone())
    }

    #[doc(hidden)]
    pub fn enter(controls: Option<&cassie_runtime::controls::QueryExecutionControls>) -> Self {
        let previous = CURRENT_ENGINE_QUERY_CONTROLS.with(|current| current.borrow().clone());
        let active = previous.clone().or_else(|| controls.cloned());
        let storage_context = active
            .as_ref()
            .map(cassie_runtime::controls::QueryExecutionControls::storage_request);
        let storage =
            cassie_storage::adapter::NativePublicationControlScope::enter(storage_context.as_ref());
        CURRENT_ENGINE_QUERY_CONTROLS.with(|current| current.replace(active));
        Self {
            previous,
            restore_engine_controls: true,
            _storage: storage,
        }
    }

    pub(crate) fn terminal_completion() -> Self {
        let previous = CURRENT_ENGINE_QUERY_CONTROLS.with(|current| current.replace(None));
        Self {
            previous,
            restore_engine_controls: true,
            _storage: cassie_storage::adapter::NativePublicationControlScope::terminal_completion(),
        }
    }
}

impl Drop for PublicationControlScope {
    fn drop(&mut self) {
        if self.restore_engine_controls {
            CURRENT_ENGINE_QUERY_CONTROLS.with(|current| current.replace(self.previous.take()));
        }
    }
}

#[cfg(test)]
#[path = "adapter/statement_read"]
pub(crate) mod statement_read {
    #[path = "tests.rs"]
    mod tests;
}

#[cfg(test)]
#[path = "adapter"]
pub(crate) mod query_scan_control {
    #[path = "query_scan_control_tests.rs"]
    mod tests;
}

pub(crate) fn engine_storage_value_hooks() -> cassie_storage::adapter::StorageValueHooks {
    cassie_storage::adapter::StorageValueHooks::new(
        decode_storage_json,
        decode_storage_typed_value,
        validate_storage_graph_fields,
        crate::midge::scalar_expression::evaluate_stored_expression,
        crate::midge::scalar_expression::evaluate_stored_predicate,
    )
    .with_scalar_expression_jsonb_type(crate::midge::scalar_expression::storage_expression_is_jsonb)
    .with_duplicate_index_diagnostic(crate::midge::scalar_expression::duplicate_index_diagnostic)
}

fn decode_storage_json(bytes: &[u8]) -> Result<serde_json::Value, cassie_storage::StorageError> {
    crate::midge::row_blob::decode_engine_json(bytes).map_err(|error| match error {
        cassie_runtime::CassieError::Parse(message) => cassie_storage::StorageError::Parse(message),
        cassie_runtime::CassieError::ResourceLimit(message) => {
            cassie_storage::StorageError::ResourceLimit(message)
        }
        cassie_runtime::CassieError::QueryCanceled => cassie_storage::StorageError::QueryCanceled,
        cassie_runtime::CassieError::DeadlineExceeded => {
            cassie_storage::StorageError::DeadlineExceeded
        }
        cassie_runtime::CassieError::RestDeadlineExceeded => {
            cassie_storage::StorageError::RestDeadlineExceeded
        }
        other => engine_callback_error(other),
    })
}

fn decode_storage_typed_value(
    value: &serde_json::Value,
    data_type: &cassie_core::types::DataType,
) -> Result<cassie_core::types::Value, cassie_storage::StorageError> {
    crate::executor::scan::try_json_to_typed_value(value, data_type).map_err(engine_callback_error)
}

fn validate_storage_graph_fields(
    schema: &cassie_core::types::Schema,
    document: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), cassie_storage::StorageError> {
    crate::executor::filter::graph_validation::validate_stored_fields(schema, document)
        .map_err(engine_callback_error)
}

fn engine_callback_error(error: cassie_runtime::CassieError) -> cassie_storage::StorageError {
    cassie_storage::StorageError::EngineCallback(Box::new(error))
}

#[cfg(test)]
mod error_roundtrip_tests {
    use cassie_runtime::CassieError;
    use cassie_storage::StorageError;

    #[test]
    fn should_restore_the_original_engine_error_from_a_storage_callback() {
        // Arrange
        let original = CassieError::Parse("bad stored JSON".to_owned());
        let callback_error = StorageError::EngineCallback(Box::new(original));

        // Act
        let restored = CassieError::from(callback_error);

        // Assert
        assert!(matches!(restored, CassieError::Parse(message) if message == "bad stored JSON"));
    }
}

#[cfg(test)]
mod storage_codec_error_tests {
    use cassie_runtime::CassieError;

    #[test]
    fn should_keep_malformed_chunk_sqlstate_after_storage_conversion() {
        // Arrange
        let malformed = b"bad";

        // Act
        let error = cassie_storage::column_batch_format_v1::decode_column_chunk(malformed)
            .map_err(CassieError::from)
            .expect_err("malformed bytes");

        // Assert
        assert_eq!(error.sql_state(), "42601");
        assert!(matches!(
            error,
            CassieError::Parse(ref message)
                if message == "truncated column-batch record"
        ));
    }
}
