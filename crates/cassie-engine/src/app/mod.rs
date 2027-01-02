use std::cmp::Ordering as CmpOrdering;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use serde::Serialize;
use uuid::Uuid;

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};

use crate::catalog::{normalize_role_name, Catalog, FieldConstraint, RoleMeta};
use crate::config::{
    CassieRuntimeConfig, CohereRuntimeConfig, EmbeddingsRuntimeConfig, LocalRuntimeConfig,
    OpenAiCompatibleRuntimeConfig, OpenAiRuntimeConfig, SelfHostedEmbeddingRuntimeConfig,
    VoyageRuntimeConfig,
};
use crate::embeddings::{
    cohere::{CohereProvider, CohereProviderConfig},
    compatible::{OpenAiCompatibleProvider, OpenAiCompatibleProviderConfig},
    local::{LocalProvider, LocalProviderConfig},
    ollama::{OllamaProvider, OllamaProviderConfig},
    openai::{OpenAiProvider, OpenAiProviderConfig},
    tei::{TeiProvider, TeiProviderConfig},
    voyage::{VoyageProvider, VoyageProviderConfig},
    DistanceMetric, Embedding, NormalizedVectorRecord, VectorIndexRecord, VectorIndexType,
};
use crate::executor::{vector_prefilter_fallback_reason, vector_prefilter_supported};
use crate::runtime::{query_cache, RuntimeFeedbackKey, RuntimeFeedbackObservation, RuntimeState};
use crate::sql::ast::{
    QueryStatement, TransactionAction, TransactionIsolation, TransactionStatement,
};
use crate::sql::binder;
use crate::types::{Value, Vector};
use cassie_catalog::CollectionSchema;
use cassie_storage::adapter::{DocumentRef, Midge, MidgeScanTimings, RowDecode, RowFilter};

pub(crate) fn field_value_is_sql_null(
    value: Option<&serde_json::Value>,
    schema: Option<&CollectionSchema>,
    field: &str,
) -> bool {
    let Some(value) = value else {
        return true;
    };
    value.is_null()
        && !schema.is_some_and(|schema| {
            schema.fields.iter().any(|candidate| {
                candidate.name == field
                    && matches!(
                        candidate.data_type,
                        crate::types::DataType::Json | crate::types::DataType::Jsonb
                    )
            })
        })
}
use crate::vector::{cosine_distance_from_normalized_query, normalize as normalize_vector};

mod access;
#[doc(hidden)]
pub use access::relation_readable;
pub(crate) use access::{require_table_read, session_is_unprivileged};
mod cache;
mod copy_csv;
mod copy_statistics;
#[doc(hidden)]
pub use cassie_catalog::catalog::copy_decode;
#[doc(hidden)]
pub mod enum_parameters;
mod error_conversions;
pub(crate) use error_conversions::sql_error;
mod activity_read;
mod feedback_pending;
pub mod network_sessions;
mod session;
pub(crate) mod session_activity;
mod session_objects;
mod session_schema;
pub(crate) use session_schema::{resolved_search_path, selected_schemas};
mod session_sequences;
mod session_settings;
mod state;
mod statement_display;
mod statement_gates;
pub mod transport;
mod vector_backfill;
mod vector_write;
pub(crate) use vector_write::requests as embedding_requests;
mod write_options;

use cache::{
    current_time_millis, NormalizedVectorCacheEntry, NormalizedVectorCacheKey, PlanCacheProvenance,
    QueryEmbeddingCacheKey, VectorSearchResultCacheKey,
};
pub(crate) use existing_constraint_checks::AddedColumnDefault;
use session::foreign_key_timing;
pub(crate) use session::is_projection_write_mode;
pub use session::CassieSession;
pub(crate) use session::PrivateOutputs;
pub use session::{BoundReadScope, BoundReadView, IdleTimeoutKind, SessionTransactionStatus};
pub(crate) use session::{
    CollectionChanges, CommandCatalogScope, ConflictIntents, CopyBindingContext,
    OwnedConflictIntent, SessionRandom, SessionReadScope, SharedConflictSource, StagedIndexScan,
    StagedRowCursor, StagedWriteSnapshot, StatementDataRead, StatementMutationBatch,
    StatementReadControls, StatementReadScope, TransactionRowChange,
};
#[doc(hidden)]
pub use session::{CopyCommandOwner, FailureAuthority, FailureAuthorityIdentity};
pub(crate) use session::{
    CursorOptions, SessionCursor, SessionPrepared, MAX_CURSORS_PER_SESSION,
    MAX_PREPARED_PER_SESSION,
};
#[doc(hidden)]
pub use session_activity::ActivityRegistration;
#[doc(hidden)]
pub use session_settings::{all as all_session_settings, SettingKind, SettingSpec};
pub use skip_notice::SkipNotice;
pub use state::{Cassie, CassieRuntimeConfigState, RestTlsOptions};

mod auth;
pub(crate) use auth::AuthenticatedPrincipal;
#[doc(hidden)]
pub use auth::{NetworkPrincipal, NetworkRole};
mod auth_rate_limit;
mod bulk_ingest;
pub(crate) use bulk_ingest::CopyIngestOptions;
#[doc(hidden)]
pub use bulk_ingest::{copy_columns, CopyCsvOptions};
#[doc(hidden)]
pub use bulk_ingest::{CopyColumn, CopyIngestResult, CopySkippedRow};
#[doc(hidden)]
pub use copy_csv::parse_csv_payload as parse_copy_csv_payload_controlled;
#[doc(hidden)]
pub use generated_columns::{
    names as generated_column_names, refuse_copy as refuse_generated_copy,
};
mod consistency;
mod database_images;
mod databases;
mod defaults;
mod diagnostics;
mod document_scans;
mod memory_metrics;
pub(crate) use document_scans::SessionRowCursor;
mod documents;
mod embeddings;
mod existing_constraint_checks;
mod expression_checks;
pub(crate) mod foreign_key_checks;
mod foreign_key_lookup;
pub(crate) mod generated_columns;
mod graph_schema;
mod hydration;
mod lifecycle;
#[doc(hidden)]
pub use lifecycle::ServerOpenFailure;
mod operational;
mod portal_reads;
mod projection_hash_repair;
pub(crate) use portal_reads::PortalReadSpec;
#[doc(hidden)]
pub use projection_hash_repair::ProjectionHashRepairOwner;
pub(crate) mod advisory_locks;
mod check_numbers;
mod do_block;
mod domain_enforcement;
mod domain_scope;
mod enum_checks;
mod enum_notice;
mod enum_scope;
mod integer_range;
#[cfg(any(test, feature = "transport-test-hooks"))]
#[doc(hidden)]
pub mod publication_hooks;
pub(crate) mod publication_intent;
mod query;
mod query_bind;
mod query_bound;
mod query_cache_keys;
mod query_ctas;
mod query_describe;
mod query_dml_plan;
mod query_explain;
mod query_feedback;
mod query_implicit_ddl;
mod query_schema_batch;
mod skip_notice;
mod table_locks;
#[doc(hidden)]
pub use query_schema_batch::is_indexed_table_batch;
mod query_column_origins;
mod query_lifecycle;
mod query_operation;
mod query_result_eligibility;
mod query_wire;
mod query_wire_memo;
pub(crate) use domain_enforcement::DomainRowRule;
mod type_scope;
pub(crate) use query_feedback::USER_SEARCH_PATH_ENTRY;
#[doc(hidden)]
pub use type_scope::{PreflightStatement, ResultShapeContext};
#[cfg(test)]
mod cloud_scan_tests;
mod external_role;
#[cfg(test)]
mod external_role_tests;
mod iam_roles;
mod projection_publication;
mod query_metrics;
mod query_parameters;
mod query_prepared;
#[doc(hidden)]
pub use query_prepared::PgwireSqlPrepared;
mod query_transactions;
mod referential;
mod registry;
mod replay;
mod restored_sequence_repair;
mod roles;
mod row_owner_waits;
pub use external_role::ExternalRoleAuthority;
#[doc(hidden)]
pub use iam_roles::AwsIamLoginAttempt;
pub(crate) use row_owner_waits::{RowIds, UnsessionedRowClaim};
mod schema_cleanup;
pub(crate) mod sequence_blocks;
mod sequence_name_repair;
mod snapshots;
mod stale_check_repair;
mod stale_rollup_repair;
mod statement_mutation;
mod table_alteration;
mod temporary_tables;
mod transaction_unique_waits;
#[cfg(test)]
pub(crate) use transaction_unique_waits::install_row_wait_observer;
pub(crate) use transaction_unique_waits::{
    RowKeyClaim, TransactionUniqueWaits, UniqueKeyClaim, UniqueTransactionKey,
};
mod index_scans;
mod outdated_indexes;
mod storage_recovery;
mod transaction_semantics;
mod transaction_snapshot;
mod unique_rules;
pub(crate) use unique_rules::UniqueRule;
mod unique_wait_keys;
#[doc(hidden)]
pub use transaction_semantics::implicit_ddl_supported;
pub(crate) use unique_wait_keys::{composite_arbiter_index, ArbiterKeys, StatementUniqueKeys};
mod vector_helpers;
mod vector_search;
#[doc(hidden)]
pub use vector_search::VectorSearchInput;
mod write_refresh;

pub use consistency::ProjectionManifestExportOptions;
pub use database_images::{
    DatabaseBackupStream, DatabaseRestoreSession, DATABASE_IMAGE_VERSION,
    DATABASE_IMAGE_VERSION_WITH_PROTECTED_HEADER,
};
pub use query_explain::{QueryExplainOutput, QueryExplainPlan};
#[doc(hidden)]
pub use replay::{projection_concurrency_test_guard, set_projection_replay_prepare_barriers};
pub use replay::{ProjectionReplayBatch, ProjectionReplayEvent, ProjectionReplayReport};
pub use snapshots::{CassieSnapshotManifest, CassieSnapshotOptions};

#[cfg(test)]
mod commit_unknown_outcome_tests;
#[cfg(test)]
mod database_create_retry_restart_tests;
#[cfg(test)]
mod implicit_sequence_database_tests;
#[cfg(test)]
mod local_test_storage;
#[cfg(all(test, feature = "replay-benchmark-observation"))]
mod projection_sql_durability_tests;
#[cfg(test)]
mod rollup_sum_type_tests;
#[cfg(test)]
mod row_cache_reuse_tests;

#[cfg(test)]
mod projection_sql_mode_tests;
#[cfg(test)]
mod projection_sql_restart_tests;
#[cfg(test)]
mod query_failure_admission_tests;
#[cfg(test)]
mod query_failure_basic_tests;
#[cfg(test)]
mod query_failure_converted_tests;
#[cfg(test)]
mod query_failure_quarantine_tests;
#[cfg(test)]
mod query_failure_savepoint_tests;
#[cfg(any(test, feature = "transport-test-hooks"))]
#[doc(hidden)]
pub mod query_failure_watchdog;
#[cfg(test)]
mod query_result_cache_key_tests;
#[cfg(all(test, feature = "replay-benchmark-observation"))]
mod replay_api_durability_tests;
#[cfg(test)]
mod replay_maintenance_profile_tests;
#[cfg(test)]
mod statement_read_tests;
#[cfg(test)]
mod stored_row_count_tests;
