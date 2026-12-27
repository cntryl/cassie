use super::native_memory::NativeMemoryConfiguration;
use super::{
    env, key_encoding, CassieError, ColumnFamilyHandle, Engine, NativePublicationControlScope,
    Path, Query, StorageFamily, StorageLayout, TransactionMode, WriteOptions,
};
use parking_lot::RwLock;
use parking_lot::{Mutex, ReentrantMutex};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use cassie_core::types::{DataType, Schema, Value};

use super::StorageError;
use crate::StoredRow;

const STORAGE_WRITER_HANDOFF_TIMEOUT: Duration = Duration::from_secs(90);
const SCHEMA_WRITE_ADMISSION_WAIT: Duration = Duration::from_secs(10);

pub(super) fn open_midge_engine(
    options: cntryl_midge::OpenOptions,
    writer_handoff_enabled: bool,
) -> Result<Engine, CassieError> {
    let result = if writer_handoff_enabled {
        match Engine::open(options.clone()) {
            Ok(engine) => Ok(engine),
            Err(cntryl_midge::MidgeError::LeaseHeld(_)) => {
                match Engine::prepare_replacement(options.clone(), STORAGE_WRITER_HANDOFF_TIMEOUT) {
                    Ok(prepared) => prepared.promote(STORAGE_WRITER_HANDOFF_TIMEOUT),
                    Err(cntryl_midge::MidgeError::LeaseUnavailable(_)) => Engine::open(options),
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    } else {
        Engine::open(options)
    };
    result.map_err(CassieError::from)
}

#[doc(hidden)]
pub type ScalarExpressionEvaluator = fn(&str, &str, StoredRow<'_>) -> Result<Value, StorageError>;
#[doc(hidden)]
pub type ScalarPredicateEvaluator = fn(&str, &str, StoredRow<'_>) -> Result<bool, StorageError>;

pub(super) type DuplicateIndexDiagnostic = fn(&super::IndexMeta, StoredRow<'_>) -> StorageError;

/// Engine policy callbacks required by concrete Midge operations.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct StorageValueHooks {
    pub(crate) decode_json: fn(&[u8]) -> Result<serde_json::Value, StorageError>,
    pub(crate) decode_typed_value: fn(&serde_json::Value, &DataType) -> Result<Value, StorageError>,
    pub(crate) validate_graph_fields:
        fn(&Schema, &serde_json::Map<String, serde_json::Value>) -> Result<(), StorageError>,
    pub(crate) duplicate_index_diagnostic: Option<DuplicateIndexDiagnostic>,
    pub(crate) evaluate_scalar_expression: ScalarExpressionEvaluator,
    pub(crate) evaluate_scalar_predicate: ScalarPredicateEvaluator,
    pub(crate) scalar_expression_is_jsonb:
        fn(&str, &super::RowSchema) -> Result<bool, StorageError>,
}

impl Default for StorageValueHooks {
    fn default() -> Self {
        Self {
            decode_json: |bytes| {
                serde_json::from_slice(bytes)
                    .map_err(|error| StorageError::Parse(error.to_string()))
            },
            decode_typed_value: |_, _| {
                Err(StorageError::Unsupported(
                    "typed JSON decoding requires engine policy hooks".to_owned(),
                ))
            },
            validate_graph_fields: |_, _| {
                Err(StorageError::Unsupported(
                    "graph validation requires engine policy hooks".to_owned(),
                ))
            },
            evaluate_scalar_expression: |_, _, _| {
                Err(StorageError::Unsupported(
                    "scalar index evaluation requires engine policy hooks".to_owned(),
                ))
            },
            duplicate_index_diagnostic: None,
            scalar_expression_is_jsonb: |_, _| Ok(false),
            evaluate_scalar_predicate: |_, _, _| {
                Err(StorageError::Unsupported(
                    "scalar predicate evaluation requires engine policy hooks".to_owned(),
                ))
            },
        }
    }
}

impl StorageValueHooks {
    #[doc(hidden)]
    #[must_use]
    pub const fn with_duplicate_index_diagnostic(
        mut self,
        diagnostic: fn(&super::IndexMeta, StoredRow<'_>) -> StorageError,
    ) -> Self {
        self.duplicate_index_diagnostic = Some(diagnostic);
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn with_scalar_expression_jsonb_type(
        mut self,
        check: fn(&str, &super::RowSchema) -> Result<bool, StorageError>,
    ) -> Self {
        self.scalar_expression_is_jsonb = check;
        self
    }

    #[doc(hidden)]
    pub const fn new(
        decode_json: fn(&[u8]) -> Result<serde_json::Value, StorageError>,
        decode_typed_value: fn(&serde_json::Value, &DataType) -> Result<Value, StorageError>,
        validate_graph_fields: fn(
            &Schema,
            &serde_json::Map<String, serde_json::Value>,
        ) -> Result<(), StorageError>,
        evaluate_scalar_expression: ScalarExpressionEvaluator,
        evaluate_scalar_predicate: ScalarPredicateEvaluator,
    ) -> Self {
        Self {
            decode_json,
            decode_typed_value,
            validate_graph_fields,
            evaluate_scalar_expression,
            evaluate_scalar_predicate,
            duplicate_index_diagnostic: None,
            scalar_expression_is_jsonb: |_, _| Ok(false),
        }
    }
}

#[path = "storage_compatibility.rs"]
mod storage_compatibility;

#[derive(Eq, Hash, PartialEq)]
enum WriteGateName {
    Collection(String),
    ProjectionPublication(String),
}

pub struct Midge {
    pub(super) engine: Engine,
    pub(super) write_policy: super::storage_config::WritePolicy,
    pub(super) native_memory_configuration: NativeMemoryConfiguration,
    compatibility_gate: Mutex<Option<storage_compatibility::Compatibility>>,
    compatibility_is_memory: bool,
    /// Keys of typed text that an earlier layout wrote are not rebuilt yet.
    pub(super) typed_keys_outdated: std::sync::atomic::AtomicBool,
    bootstrap_gate: Mutex<()>,
    pub(super) storage_layout: OnceLock<StorageLayout>,
    pub(super) database_families: RwLock<BTreeMap<String, super::DatabaseFamily>>,
    pub(super) default_database: String,
    write_gates: Mutex<HashMap<WriteGateName, Arc<ReentrantMutex<()>>>>,
    referential_write_gate: ReentrantMutex<()>,
    pub(super) sequence_resets: std::sync::atomic::AtomicU64,
    pub(super) publication: super::publication::PublicationCoordinator,
    query_scan_entries: AtomicU64,
    query_scans_opened: AtomicU64,
    write_stall_clear_waits: AtomicUsize,
    graph_reference_reads: AtomicU64,
    column_validation_reads: AtomicU64,
    column_field_reads: super::ColumnFieldReadCounters,
    column_vector_reads: super::ColumnVectorReadCounters,
    pub(super) column_pruning: super::ColumnPruningState,
    pub(super) column_batch_operational_metrics: Mutex<super::ColumnBatchOperationalMetrics>,
    pub(super) fulltext_maintenance_metrics: super::fulltext_retrieval::FulltextMaintenanceMetrics,
    pub(super) vector_index_maintenance_metrics:
        super::vector_indexes::VectorIndexMaintenanceMetrics,
    value_hooks: OnceLock<StorageValueHooks>,
    pub(super) lane_cache: super::lane_cache::LaneCache,
    pub(super) row_cache: super::row_cache::RowCache,
    /// Scalar index probe results (`scalar_indexes/probe_cache.rs`).
    pub(super) index_probe_cache: super::row_cache::RowCache,
    /// The native commit generation at which a cleanup check last left nothing pending.
    pub(super) schema_cleanup_clean_generation: AtomicU64,
    pub(super) truncation_log: super::truncation_log::TruncationLog,
}

impl Drop for Midge {
    fn drop(&mut self) {
        if let Err(error) = self.engine.shutdown(Duration::from_secs(5)) {
            tracing::warn!(%error, "Midge graceful shutdown did not complete");
        }
    }
}

#[cfg(test)]
mod value_hook_tests {
    use super::StorageValueHooks;
    use crate::adapter::StorageError;
    use cassie_core::types::Schema;

    #[test]
    fn should_wait_for_database_write_stall_clear() {
        // Arrange
        let midge = super::super::Midge::new_in_memory("postgres").expect("memory Midge");

        // Act
        let cleared = midge
            .wait_for_write_stall_clear("postgres", std::time::Duration::from_millis(1))
            .expect("stall clear wait");

        // Assert
        assert!(cleared);
    }

    #[test]
    fn should_reject_graph_validation_without_engine_policy_hooks() {
        // Arrange
        let hooks = StorageValueHooks::default();
        let schema = Schema { fields: Vec::new() };
        let document = serde_json::Map::new();

        // Act
        let result = (hooks.validate_graph_fields)(&schema, &document);

        // Assert
        assert!(matches!(result, Err(StorageError::Unsupported(_))));
    }
}

impl Midge {
    #[cfg(any(test, feature = "storage-test-hooks"))]
    #[doc(hidden)]
    pub fn reset_write_stall_clear_waits_for_test(&self) {
        self.write_stall_clear_waits.store(0, Ordering::Relaxed);
    }

    #[cfg(any(test, feature = "storage-test-hooks"))]
    #[doc(hidden)]
    #[must_use]
    pub fn write_stall_clear_waits_for_test(&self) -> usize {
        self.write_stall_clear_waits.load(Ordering::Relaxed)
    }

    /// Waits for Midge native write pressure to clear for a logical database.
    ///
    /// # Errors
    ///
    /// Returns storage errors if the database family or native wait cannot be resolved.
    pub(crate) fn wait_for_write_stall_clear(
        &self,
        database: &str,
        timeout: std::time::Duration,
    ) -> Result<bool, CassieError> {
        self.write_stall_clear_waits.fetch_add(1, Ordering::Relaxed);
        let family = self.database_family(database)?.id();
        self.engine
            .wait_for_write_stall_clear(family, timeout)
            .map_err(CassieError::from)
    }

    /// Waits until Midge admits writes to the schema family, or for as long as a
    /// flush may take. A commit that is still refused then reports the pressure.
    pub(super) fn wait_for_schema_write_admission(&self) -> Result<(), CassieError> {
        NativePublicationControlScope::check_current()?;
        if self.uses_memory_storage() {
            // Memory storage has no flush. Let the single publication commit
            // report any refusal without waiting for a flush that cannot run.
            return Ok(());
        }
        let schema = self.ensure_families_ready()?.schema.id();
        let _wait = cassie_runtime::backend_wait::wait(
            cassie_runtime::backend_wait::WaitKind::StorageWrite,
        );
        let _cleared = self
            .engine
            .wait_for_write_stall_clear(schema, SCHEMA_WRITE_ADMISSION_WAIT)
            .map_err(CassieError::from)?;
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn new() -> Result<Self, CassieError> {
        let data_dir = env::var("CASSIE_STORAGE_PATH").unwrap_or_else(|_| "./.cassie".to_string());
        Self::new_with_data_dir(data_dir)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn new_with_data_dir(data_dir: impl AsRef<Path>) -> Result<Self, CassieError> {
        Self::new_with_data_dir_and_default_database(data_dir, "postgres")
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn new_with_data_dir_and_default_database(
        data_dir: impl AsRef<Path>,
        default_database: impl Into<String>,
    ) -> Result<Self, CassieError> {
        let config = super::storage_config::open_config(data_dir.as_ref())?;
        Self::open_with_write_policy(
            config.open_options,
            default_database,
            config.write_policy,
            config.writer_handoff.is_some(),
        )
    }

    /// Opens environment-selected storage with the requested native memory limits.
    /// # Errors
    /// Returns an error if the storage path or memory limits cannot be opened.
    pub fn new_with_data_dir_database_and_memory_limits(
        data_dir: &Path,
        database: &str,
        budget: Option<usize>,
        memtable: Option<usize>,
    ) -> Result<Self, CassieError> {
        Self::open_environment_storage(data_dir, database, budget, memtable)
            .map_err(super::EnvironmentOpenFailure::into_error)
    }

    /// Opens an in-memory Midge instance.
    /// # Errors
    /// Returns an error if Midge cannot initialize its in-memory store.
    pub fn new_in_memory(default_database: impl Into<String>) -> Result<Self, CassieError> {
        Self::new_in_memory_with_limits(default_database, None, None)
    }

    /// Opens an in-memory Midge instance with optional native memory limits.
    /// # Errors
    /// Returns an error if Midge cannot initialize with the requested limits.
    pub fn new_in_memory_with_limits(
        default_database: impl Into<String>,
        budget: Option<usize>,
        memtable: Option<usize>,
    ) -> Result<Self, CassieError> {
        super::storage_config::reject_handoff_for_memory_storage()?;
        let options = super::native_memory::build_options_with_limits(
            super::storage_config::memory_open_options(),
            budget,
            memtable,
        )?;
        Self::open_with_write_policy(
            options,
            default_database,
            super::storage_config::WritePolicy::Local,
            false,
        )
    }

    pub(super) fn open_with_write_policy(
        options: cntryl_midge::OpenOptions,
        default_database: impl Into<String>,
        write_policy: super::storage_config::WritePolicy,
        writer_handoff_enabled: bool,
    ) -> Result<Self, CassieError> {
        let native_memory_configuration = NativeMemoryConfiguration::from_options(&options);
        let compatibility_is_memory = matches!(options.storage(), cntryl_midge::Storage::InMemory);
        let storage_cpu_budget_millicores = options.cpu_budget_millicores();
        let storage_flush_workers = options.flush_concurrency();
        let storage_compaction_workers = options.compaction_concurrency();
        let engine = open_midge_engine(options, writer_handoff_enabled)?;
        tracing::info!(
            storage_cpu_budget_millicores,
            storage_flush_workers,
            storage_compaction_workers,
            "Opened Midge with effective storage worker limits"
        );
        let publication = super::publication::PublicationCoordinator::default();
        if writer_handoff_enabled
            || write_policy == super::storage_config::WritePolicy::CloudBackground
        {
            publication.admit_shared_writers();
        }
        Ok(Self {
            engine,
            native_memory_configuration,
            write_policy,
            compatibility_gate: Mutex::new(None),
            compatibility_is_memory,
            typed_keys_outdated: std::sync::atomic::AtomicBool::new(false),
            bootstrap_gate: Mutex::new(()),
            storage_layout: OnceLock::new(),
            database_families: RwLock::new(BTreeMap::new()),
            default_database: default_database.into(),
            write_gates: Mutex::new(HashMap::new()),
            referential_write_gate: ReentrantMutex::new(()),
            sequence_resets: std::sync::atomic::AtomicU64::new(0),
            publication,
            query_scan_entries: AtomicU64::new(0),
            query_scans_opened: AtomicU64::new(0),
            write_stall_clear_waits: AtomicUsize::new(0),
            graph_reference_reads: AtomicU64::new(0),
            column_validation_reads: AtomicU64::new(0),
            column_field_reads: super::ColumnFieldReadCounters::default(),
            column_vector_reads: super::ColumnVectorReadCounters::default(),
            column_pruning: super::ColumnPruningState::default(),
            column_batch_operational_metrics: Mutex::new(
                super::ColumnBatchOperationalMetrics::default(),
            ),
            fulltext_maintenance_metrics:
                super::fulltext_retrieval::FulltextMaintenanceMetrics::default(),
            vector_index_maintenance_metrics:
                super::vector_indexes::VectorIndexMaintenanceMetrics::default(),
            value_hooks: OnceLock::new(),
            lane_cache: super::lane_cache::LaneCache::default(),
            row_cache: super::row_cache::RowCache::default(),
            index_probe_cache: super::row_cache::RowCache::new(
                super::row_cache::index_probe_budget(super::row_cache::DEFAULT_ROW_CACHE_MAX_BYTES),
            ),
            // Below every generation: the first check after opening always scans.
            schema_cleanup_clean_generation: AtomicU64::new(0),
            truncation_log: super::truncation_log::TruncationLog::default(),
        })
    }

    #[doc(hidden)]
    pub fn install_value_hooks(&self, hooks: StorageValueHooks) -> Result<(), CassieError> {
        self.value_hooks
            .set(hooks)
            .map_err(|_| CassieError::Execution("storage value hooks already installed".into()))
    }

    pub(crate) fn value_hooks(&self) -> StorageValueHooks {
        self.value_hooks.get().copied().unwrap_or_default()
    }

    #[cfg(any(test, feature = "storage-test-hooks"))]
    #[doc(hidden)]
    pub fn new_cloud_simulated_for_test(
        cache_path: impl AsRef<Path>,
        default_database: impl Into<String>,
        strict: bool,
    ) -> Result<Self, CassieError> {
        Self::new_cloud_simulated_with_lease_for_test(
            cache_path,
            default_database,
            strict,
            std::time::Duration::from_secs(300),
        )
    }

    #[cfg(any(test, feature = "storage-test-hooks"))]
    #[doc(hidden)]
    pub fn new_cloud_simulated_with_lease_for_test(
        cache_path: impl AsRef<Path>,
        default_database: impl Into<String>,
        strict: bool,
        lease_ttl: std::time::Duration,
    ) -> Result<Self, CassieError> {
        Self::new_cloud_simulated_with_lease_and_skew_for_test(
            cache_path,
            default_database,
            strict,
            lease_ttl,
            lease_ttl / 2,
        )
    }

    #[cfg(any(test, feature = "storage-test-hooks"))]
    #[doc(hidden)]
    pub fn new_cloud_simulated_with_lease_and_skew_for_test(
        cache_path: impl AsRef<Path>,
        default_database: impl Into<String>,
        strict: bool,
        lease_ttl: std::time::Duration,
        lease_clock_skew_tolerance: std::time::Duration,
    ) -> Result<Self, CassieError> {
        if strict {
            return Err(CassieError::Unsupported(
                "strict cloud durability is unavailable under Cassie's buffered WAL policy"
                    .to_owned(),
            ));
        }
        let options = cntryl_midge::OpenOptions::cloud_simulated(
            cache_path.as_ref(),
            "cassie-test",
            "startup",
        )
        .lease_ttl(lease_ttl)
        .lease_clock_skew_tolerance(lease_clock_skew_tolerance)
        .build()
        .map_err(CassieError::from)?;
        let write_policy = super::storage_config::WritePolicy::CloudBackground;
        Self::open_with_write_policy(options, default_database, write_policy, false)
    }

    #[cfg(any(test, feature = "storage-test-hooks"))]
    #[doc(hidden)]
    pub fn shutdown_owned_for_test(
        self: Arc<Self>,
        timeout: Duration,
    ) -> Result<(), cntryl_midge::MidgeError> {
        let mut owned = Arc::try_unwrap(self).map_err(|shared| {
            cntryl_midge::MidgeError::Busy(format!(
                "owned fixture shutdown requires exclusive adapter ownership; {} owners remain",
                Arc::strong_count(&shared)
            ))
        })?;
        owned.engine.shutdown(timeout)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn new_strict_with_data_dir(data_dir: impl AsRef<Path>) -> Result<Self, CassieError> {
        Self::new_strict_with_data_dir_and_default_database(data_dir, "postgres")
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn new_strict_with_data_dir_and_default_database(
        data_dir: impl AsRef<Path>,
        default_database: impl Into<String>,
    ) -> Result<Self, CassieError> {
        Self::new_local_with_limits(data_dir, default_database, None, None)
    }

    /// Opens explicit local storage with optional native memory limits.
    /// # Errors
    /// Returns an error if the directory or requested limits cannot be opened.
    pub fn new_local_with_limits(
        data_dir: impl AsRef<Path>,
        default_database: impl Into<String>,
        budget: Option<usize>,
        memtable: Option<usize>,
    ) -> Result<Self, CassieError> {
        let writer_handoff = super::storage_config::writer_handoff_from_process_env()?;
        let builder = cntryl_midge::OpenOptions::local(data_dir.as_ref());
        let builder = match writer_handoff {
            Some(handoff) => builder.writer_handoff(handoff.midge_config()),
            None => builder,
        };
        let options = super::native_memory::build_options_with_limits(builder, budget, memtable)?;
        Self::open_with_write_policy(
            options,
            default_database,
            super::storage_config::WritePolicy::Local,
            writer_handoff.is_some(),
        )
    }

    /// Lists physical family names for recovery fixture assertions.
    ///
    /// # Errors
    /// Returns the native catalog read error.
    #[cfg(any(test, feature = "storage-test-hooks"))]
    #[doc(hidden)]
    pub fn physical_family_names_for_test(&self) -> Result<Vec<String>, CassieError> {
        Ok(self
            .engine
            .list_column_families()?
            .iter()
            .map(|family| family.name().to_owned())
            .collect())
    }

    /// Opens local storage whose writer lease expires quickly, so a test that
    /// kills a child process can reopen the store without waiting out the
    /// default 30 second lease.
    #[cfg(any(test, feature = "storage-test-hooks"))]
    #[doc(hidden)]
    pub fn new_local_short_lease_for_test(
        data_dir: impl AsRef<Path>,
        default_database: impl Into<String>,
        ttl: std::time::Duration,
    ) -> Result<Self, CassieError> {
        let options = cntryl_midge::OpenOptions::local(data_dir.as_ref())
            .lease_ttl(ttl)
            .build()
            .map_err(CassieError::from)?;
        Self::open_with_write_policy(
            options,
            default_database,
            super::storage_config::WritePolicy::Local,
            false,
        )
    }

    #[must_use]
    pub fn write_options_replayable(&self) -> WriteOptions {
        self.write_policy.replayable()
    }

    #[must_use]
    pub fn write_options_buffered(&self) -> WriteOptions {
        self.write_policy.buffered()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn query_scan_entries_for_diagnostics(&self) -> u64 {
        self.query_scan_entries.load(Ordering::Relaxed)
    }

    /// Storage scans opened by row cursors. Each one costs a search of every
    /// overlapping file, so readers share a scan between rows.
    #[doc(hidden)]
    #[must_use]
    pub fn query_scans_opened_for_diagnostics(&self) -> u64 {
        self.query_scans_opened.load(Ordering::Relaxed)
    }

    /// Rows, index entries and point reads the `cassie_graph` reference constructors
    /// performed to find their elements (#1355).
    #[doc(hidden)]
    #[must_use]
    pub fn graph_reference_reads_for_diagnostics(&self) -> u64 {
        self.graph_reference_reads.load(Ordering::Relaxed)
    }

    pub fn record_graph_reference_reads(&self, reads: u64) {
        self.graph_reference_reads
            .fetch_add(reads, Ordering::Relaxed);
    }

    /// Field entries and owner-marker lookups performed by complete-source
    /// column ownership validation, separate from visited row markers.
    #[doc(hidden)]
    #[must_use]
    pub fn column_validation_reads_for_diagnostics(&self) -> u64 {
        self.column_validation_reads.load(Ordering::Relaxed)
    }

    /// Field payload fetches, decodes and retained value bytes of column
    /// table reads, separate from marker reads and ownership validation reads.
    #[doc(hidden)]
    #[must_use]
    pub fn column_field_reads_for_diagnostics(&self) -> super::ColumnFieldReadSnapshot {
        self.column_field_reads.snapshot()
    }

    /// Vector reader scans, batches, lanes, pruned segments, fetched and decoded
    /// values, row documents built by any column reader, and staged rows
    /// merged. Difference two snapshots with `since`.
    #[doc(hidden)]
    #[must_use]
    pub fn column_vector_reads_for_diagnostics(&self) -> super::ColumnVectorReadSnapshot {
        self.column_vector_reads.snapshot()
    }

    /// Whether column scans may read vector batches.
    pub fn column_vector_enabled(&self) -> bool {
        self.column_vector_reads.enabled()
    }

    /// Forces column scans to read row documents (`false`) or restores vector
    /// batches. Differential tests use it to compare the two readers.
    #[doc(hidden)]
    pub fn set_column_vector_enabled_for_diagnostics(&self, enabled: bool) {
        self.column_vector_reads.set_enabled(enabled);
    }

    pub fn column_vector_counters(&self) -> &super::ColumnVectorReadCounters {
        &self.column_vector_reads
    }

    pub(super) fn column_field_reads(&self) -> &super::ColumnFieldReadCounters {
        &self.column_field_reads
    }

    pub(super) fn record_column_validation_read(&self) {
        self.column_validation_reads.fetch_add(1, Ordering::Relaxed);
    }

    /// Full-text index write-cost counters merged into the `search` metrics.
    #[must_use]
    pub fn fulltext_maintenance_metrics(&self) -> serde_json::Value {
        self.fulltext_maintenance_metrics.snapshot()
    }

    pub(super) fn record_query_scan_entry(&self) {
        self.query_scan_entries.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn record_query_scan_opened(&self) {
        self.query_scans_opened.fetch_add(1, Ordering::Relaxed);
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn bootstrap_families(&self) -> Result<StorageLayout, CassieError> {
        self.publication.ensure_recovered()?;
        self.ensure_families_ready()?;
        self.publication.ensure_recovered()?;
        self.storage_layout().ok_or_else(|| {
            CassieError::StorageBootstrap("failed to initialize midge storage families".to_string())
        })
    }

    fn bootstrap_families_inner(&self) -> Result<StorageLayout, CassieError> {
        self.check_existing_layout_admission()?;
        let schema = self.get_or_create_family(StorageFamily::Schema)?;
        let temp = self.get_or_create_family(StorageFamily::Temp)?;

        if schema.id() == temp.id() {
            return Err(CassieError::StorageBootstrap(
                "family ids must be distinct for schema/temp families".to_string(),
            ));
        }

        self.ensure_lexkey_layout_ready(&schema)?;
        self.fence_existing_storage_compatibility(schema.id())?;
        self.replay_database_lifecycle_operations(&schema)?;
        let default_family = self.ensure_default_database(&schema)?;
        let database_families = self.load_database_families(&schema)?;
        *self.database_families.write() = database_families.clone();

        Ok(StorageLayout {
            schema,
            data: default_family.handle,
            temp,
            database_families: database_families
                .into_iter()
                .map(|(name, family)| (name, family.handle))
                .collect(),
        })
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn ensure_families_ready(&self) -> Result<&StorageLayout, CassieError> {
        if self.storage_layout.get().is_none() {
            #[cfg(test)]
            bootstrap_tests::before_bootstrap_gate();
            let _guard = storage_compatibility::frontier::lock_interruptibly(&self.bootstrap_gate)?;
            if self.storage_layout.get().is_none() {
                #[cfg(test)]
                bootstrap_tests::initializing_bootstrap();
                let layout = self.bootstrap_families_inner()?;
                #[cfg(test)]
                if bootstrap_tests::fail_after_initialization() {
                    return Err(CassieError::StorageBootstrap(
                        "controlled failure after persisted initialization".to_owned(),
                    ));
                }
                let _ = self.storage_layout.set(layout);
            }
        }

        self.storage_layout.get().ok_or_else(|| {
            CassieError::StorageBootstrap("failed to initialize midge storage families".to_string())
        })
    }

    fn ensure_lexkey_layout_ready(&self, schema: &ColumnFamilyHandle) -> Result<(), CassieError> {
        let marker_key = key_encoding::layout_marker_key();
        let mut tx = self.begin_raw_adapter_tx(schema.id(), TransactionMode::ReadWrite)?;
        match tx.get(&marker_key).map_err(CassieError::from)? {
            Some(value) if Self::supports_storage_layout_marker(&value) => Ok(()),
            Some(value) => Err(Self::incompatible_layout_marker(&value)),
            None => {
                if let Some(family) = self.existing_unmarked_family()? {
                    return Err(Self::missing_layout_marker(&family));
                }
                tx.put(marker_key, key_encoding::LAYOUT_MARKER_VALUE.to_vec(), None)
                    .map_err(CassieError::from)?;
                tx.commit(self.write_options_buffered())
                    .map_err(CassieError::from)
            }
        }
    }

    fn check_existing_layout_admission(&self) -> Result<(), CassieError> {
        self.reject_legacy_layout_prefixes()?;
        let marker = if let Some(schema) = self.engine.get_column_family(super::SCHEMA_FAMILY_NAME)
        {
            let read = self.begin_raw_adapter_tx(schema.id(), TransactionMode::ReadOnly)?;
            read.get(&key_encoding::layout_marker_key())
                .map_err(CassieError::from)?
        } else {
            None
        };
        match marker {
            Some(value) if Self::supports_storage_layout_marker(&value) => Ok(()),
            Some(value) => Err(Self::incompatible_layout_marker(&value)),
            None => match self.existing_unmarked_family()? {
                Some(family) => Err(Self::missing_layout_marker(&family)),
                None => Ok(()),
            },
        }
    }

    fn reject_legacy_layout_prefixes(&self) -> Result<(), CassieError> {
        let families = self
            .engine
            .list_column_families()
            .map_err(CassieError::from)?;
        for family in families {
            let prefixes = if family.name() == super::SCHEMA_FAMILY_NAME {
                key_encoding::LEGACY_SCHEMA_PREFIXES
            } else if family.name() == super::TEMP_FAMILY_NAME {
                key_encoding::LEGACY_TEMP_PREFIXES
            } else {
                key_encoding::LEGACY_DATA_PREFIXES
            };
            let family_name = family.name();
            let tx = self.begin_raw_adapter_tx(family.id(), TransactionMode::ReadOnly)?;
            for prefix in prefixes {
                let scan = tx
                    .scan(&Query::new().prefix(prefix.to_vec().into()))
                    .map_err(CassieError::from)?
                    .try_collect()
                    .map_err(CassieError::from)?;
                if !scan.is_empty() {
                    return Err(CassieError::StorageBootstrap(format!(
                        "incompatible {} storage layout: found legacy key prefix '{}' in {family_name}; recreate the Midge data directory",
                        key_encoding::LAYOUT_VERSION,
                        String::from_utf8_lossy(prefix)
                    )));
                }
            }

            for prefix in key_encoding::legacy_layout_prefixes() {
                let mut scan = tx
                    .scan(&Query::new().prefix(prefix.into()))
                    .map_err(CassieError::from)?;
                if scan.next().is_some() {
                    return Err(CassieError::StorageBootstrap(format!(
                        "incompatible {} storage layout: found an older Cassie key baseline in {family_name}; recreate the Midge data directory",
                        key_encoding::LAYOUT_VERSION
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn storage_layout(&self) -> Option<StorageLayout> {
        let layout = self.storage_layout.get()?.clone();
        let families = self.database_families.read();
        Some(StorageLayout {
            data: families
                .get(&self.default_database.to_ascii_lowercase())
                .map_or(layout.data.clone(), |family| family.handle.clone()),
            database_families: families
                .iter()
                .map(|(name, family)| (name.clone(), family.handle.clone()))
                .collect(),
            ..layout
        })
    }

    /// Runs an operation while holding its collection and optional referential write gates.
    ///
    /// # Errors
    /// Returns the operation error or an error produced while waiting for a gate.
    pub fn with_transaction_write_gates<T, E>(
        &self,
        collections: &[String],
        referential: bool,
        controls: &crate::adapter::StorageRequestContext<'_>,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<CassieError>,
    {
        super::collection_gates::with_controls(
            self,
            collections,
            referential.then_some(&self.referential_write_gate),
            controls,
            operation,
        )
    }

    /// Serializes a SQL sequence update through its catalog cursor publication.
    ///
    /// The update belongs to no transaction, so another session never draws the
    /// same value, not even while a DDL statement stages its other writes.
    ///
    /// # Errors
    /// Returns the operation error or an error produced while acquiring the sequence gate.
    pub fn with_sequence_update_gate<T, E: From<CassieError>>(
        &self,
        sequence: &str,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let canonical = self.canonical_collection_name(sequence);
        let sequences = [canonical];
        let operation = || self.with_immediate_writes(operation);
        if let Some(controls) = NativePublicationControlScope::current_request_controls() {
            let context = controls.context();
            self.with_transaction_write_gates(&sequences, false, &context, operation)
        } else {
            self.with_collection_gates(&sequences, operation)
        }
    }

    pub fn with_collection_write_gates<T>(
        &self,
        collections: &[String],
        operation: impl FnOnce() -> T,
    ) -> T {
        let _referential_guard = self.referential_write_gate.lock();
        self.with_collection_gates(collections, operation)
    }

    /// Like [`Self::with_collection_write_gates`], but waits for each gate in
    /// bounded steps and returns the first interruption `check` reports. No gate
    /// is retained when the wait is interrupted.
    ///
    /// # Errors
    /// Returns the interruption error or the operation's error.
    pub fn with_collection_write_gates_interruptible<T, E>(
        &self,
        collections: &[String],
        check: impl Fn() -> Result<(), E>,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        const STEP: std::time::Duration = std::time::Duration::from_millis(2);
        let _referential_guard = loop {
            check()?;
            if let Some(guard) = self.referential_write_gate.try_lock_for(STEP) {
                break guard;
            }
        };
        let mut names = collections
            .iter()
            .map(|collection| collection.to_ascii_lowercase())
            .collect::<Vec<_>>();
        names.sort();
        names.dedup();
        let gates = names
            .iter()
            .map(|collection| self.collection_write_gate(collection))
            .collect::<Vec<_>>();
        let mut guards = Vec::with_capacity(gates.len());
        for gate in &gates {
            guards.push(loop {
                check()?;
                if let Some(guard) = gate.try_lock_for(STEP) {
                    break guard;
                }
            });
        }
        check()?;
        operation()
    }

    /// Holds only the per-collection write gates, without the global referential
    /// gate. Use it only for writes to collections outside any FOREIGN KEY.
    #[doc(hidden)]
    pub fn with_collection_gates<T>(
        &self,
        collections: &[String],
        operation: impl FnOnce() -> T,
    ) -> T {
        let mut names = collections
            .iter()
            .map(|collection| collection.to_ascii_lowercase())
            .collect::<Vec<_>>();
        names.sort();
        names.dedup();
        let gates = names
            .iter()
            .map(|collection| self.collection_write_gate(collection))
            .collect::<Vec<_>>();
        let _guards = super::collection_gates::lock_all(&gates);
        operation()
    }

    pub fn collection_write_gate(&self, collection: &str) -> Arc<ReentrantMutex<()>> {
        self.write_gate(WriteGateName::Collection(collection.to_ascii_lowercase()))
    }

    /// Serializes refresh and replay metadata across aliases of a projection.
    /// Acquire it before any referential or collection write gate.
    #[doc(hidden)]
    pub fn projection_publication_gate(&self, projection: &str) -> Arc<ReentrantMutex<()>> {
        self.write_gate(WriteGateName::ProjectionPublication(
            self.canonical_collection_name(projection),
        ))
    }

    fn write_gate(&self, name: WriteGateName) -> Arc<ReentrantMutex<()>> {
        self.write_gates
            .lock()
            .entry(name)
            .or_insert_with(|| Arc::new(ReentrantMutex::new(())))
            .clone()
    }
}

#[cfg(test)]
#[path = "core/core_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "core/bootstrap_tests.rs"]
mod bootstrap_tests;
