use super::embeddings::build_embedding_provider;
use super::iam_roles::PgwireWorkloadSelectors;
use super::session_activity::ActivityRegistry;
use super::{
    Arc, AtomicBool, BTreeMap, Cassie, CassieRuntimeConfig, Catalog, Instant, Midge, Mutex,
    Ordering, Path, RuntimeState,
};
use crate::catalog::{canonical_schema_name, DEFAULT_SCHEMA};
use crate::config::{CassieRuntimeConfigError, CassieRuntimeLimits};
use cassie_runtime::CassieError;
use cassie_storage::adapter::EnvironmentOpenFailure;
use cassie_storage::adapter::{QueryStorageRequest, UnrepairedIndex};
use std::num::NonZeroUsize;

/// One server storage-open failure, before startup hydration.
#[doc(hidden)]
#[derive(Debug)]
pub enum ServerOpenFailure {
    LeaseHeld(Box<CassieError>),
    Terminal(Box<CassieError>),
}

impl ServerOpenFailure {
    fn into_error(self) -> CassieError {
        match self {
            Self::LeaseHeld(error) | Self::Terminal(error) => *error,
        }
    }
}

fn reject_explicit_noncloud_replay_allowance(
    config: &CassieRuntimeConfig,
) -> Result<(), CassieError> {
    if config
        .storage_cloud_wal_recovery_memory_budget_bytes
        .is_some()
    {
        return Err(CassieError::Unsupported(
            "cloud WAL recovery memory requires cloud-backed storage".to_owned(),
        ));
    }
    Ok(())
}

fn validate_pgwire_sort_spill_storage(
    config: &CassieRuntimeConfig,
    is_local: impl FnOnce() -> bool,
) -> Result<(), CassieRuntimeConfigError> {
    if config.limits.pgwire_sort_spill.is_some() && !is_local() {
        return Err(CassieRuntimeConfigError::PgwireSortSpillStorageMode);
    }
    Ok(())
}

fn configure_engine_storage(
    midge: &Midge,
    limits: &CassieRuntimeLimits,
) -> Result<(), CassieError> {
    midge.install_value_hooks(crate::midge::adapter::engine_storage_value_hooks())?;
    midge.configure_lane_cache_budget(limits.lane_cache_max_bytes);
    midge.configure_row_cache_budget(limits.row_cache_max_bytes);
    midge
        .configure_repeatable_history_budgets(
            limits.repeatable_read_history_memory_budget_bytes,
            limits.effective_repeatable_read_history_aggregate_memory_budget_bytes(),
        )
        .map_err(CassieError::from)
}

impl Cassie {
    /// Creates an isolated ephemeral instance using Midge's in-memory storage.
    ///
    /// Storage environment variables do not override this explicit mode. Use a
    /// data-directory constructor when persistence or restart is required.
    /// Optional native-memory settings apply to memory construction; absent settings retain Midge defaults.
    ///
    /// # Errors
    ///
    /// Returns an error when configuration, storage or provider initialization fails.
    pub fn new_in_memory_with_config(
        runtime_config: CassieRuntimeConfig,
    ) -> Result<Self, CassieError> {
        runtime_config.limits.validate_admission_limits()?;
        reject_explicit_noncloud_replay_allowance(&runtime_config)?;
        validate_pgwire_sort_spill_storage(&runtime_config, || false)?;
        let midge = Arc::new(Midge::new_in_memory_with_limits(
            &runtime_config.database,
            runtime_config.storage_memory_budget_bytes,
            runtime_config.storage_memtable_size_bytes,
        )?);
        Self::new_with_midge_and_config(midge, runtime_config)
    }

    /// Creates an instance with explicit local Midge storage in `data_dir`.
    ///
    /// Storage environment variables do not override this explicit mode.
    ///
    /// # Errors
    ///
    /// Returns an error when configuration, storage or provider initialization fails.
    pub fn new_local_with_data_dir_and_config(
        data_dir: impl AsRef<Path>,
        runtime_config: CassieRuntimeConfig,
    ) -> Result<Self, CassieError> {
        runtime_config.limits.validate_admission_limits()?;
        reject_explicit_noncloud_replay_allowance(&runtime_config)?;
        let midge = Arc::new(Midge::new_local_with_limits(
            data_dir,
            &runtime_config.database,
            runtime_config.storage_memory_budget_bytes,
            runtime_config.storage_memtable_size_bytes,
        )?);
        Self::new_with_midge_and_config(midge, runtime_config)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn new() -> Result<Self, CassieError> {
        let data_dir =
            std::env::var("CASSIE_STORAGE_PATH").unwrap_or_else(|_| "./.cassie".to_string());
        Self::new_with_data_dir_and_config(data_dir, CassieRuntimeConfig::from_env()?)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn new_with_data_dir(data_dir: impl AsRef<Path>) -> Result<Self, CassieError> {
        Self::new_with_data_dir_and_config(data_dir, CassieRuntimeConfig::from_env()?)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn new_with_data_dir_and_config(
        data_dir: impl AsRef<Path>,
        runtime_config: CassieRuntimeConfig,
    ) -> Result<Self, CassieError> {
        Self::try_open_for_server(data_dir, runtime_config).map_err(ServerOpenFailure::into_error)
    }

    /// Attempts one open with the server's finalized runtime configuration.
    /// # Errors
    /// Separates an ordinary writer-lease conflict from other startup failures.
    #[doc(hidden)]
    pub fn try_open_for_server(
        data_dir: impl AsRef<Path>,
        runtime_config: CassieRuntimeConfig,
    ) -> Result<Self, ServerOpenFailure> {
        Self::try_open_for_server_inner(data_dir.as_ref(), runtime_config, None, None)
    }

    /// Attempts a server open with a nonblocking native cloud lease-loss notification.
    /// # Errors
    /// Separates an ordinary writer-lease conflict from other startup failures.
    #[doc(hidden)]
    pub fn try_open_for_server_with_lease_loss(
        data_dir: impl AsRef<Path>,
        runtime_config: CassieRuntimeConfig,
        on_lease_loss: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, ServerOpenFailure> {
        Self::try_open_for_server_with_cloud_flush_cap(
            data_dir,
            runtime_config,
            None,
            on_lease_loss,
        )
    }

    /// Attempts a server open with a container-derived runtime cloud flush cap and lease-loss notification.
    /// # Errors
    /// Separates an ordinary writer-lease conflict from other startup failures.
    #[doc(hidden)]
    pub fn try_open_for_server_with_cloud_flush_cap(
        data_dir: impl AsRef<Path>,
        runtime_config: CassieRuntimeConfig,
        cloud_flush_cap: Option<NonZeroUsize>,
        on_lease_loss: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, ServerOpenFailure> {
        Self::try_open_for_server_inner(
            data_dir.as_ref(),
            runtime_config,
            cloud_flush_cap,
            Some(Box::new(on_lease_loss)),
        )
    }

    fn try_open_for_server_inner(
        data_dir: &Path,
        runtime_config: CassieRuntimeConfig,
        cloud_flush_cap: Option<NonZeroUsize>,
        on_lease_loss: Option<Box<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, ServerOpenFailure> {
        runtime_config
            .limits
            .validate_admission_limits()
            .map_err(|error| ServerOpenFailure::Terminal(Box::new(error.into())))?;
        validate_pgwire_sort_spill_storage(&runtime_config, Midge::environment_uses_local_storage)
            .map_err(|error| ServerOpenFailure::Terminal(Box::new(error.into())))?;
        let midge = Midge::open_environment_storage_with_cloud_recovery_budget(
            data_dir,
            &runtime_config.database,
            runtime_config.storage_memory_budget_bytes,
            runtime_config.storage_memtable_size_bytes,
            runtime_config.storage_cloud_wal_recovery_memory_budget_bytes,
            cloud_flush_cap,
            on_lease_loss,
        )
        .map_err(|failure| match failure {
            EnvironmentOpenFailure::LeaseHeld(error) => {
                ServerOpenFailure::LeaseHeld(Box::new(error.into()))
            }
            EnvironmentOpenFailure::Terminal(error) => {
                ServerOpenFailure::Terminal(Box::new(error.into()))
            }
        })?;
        Self::new_with_midge_and_config(Arc::new(midge), runtime_config)
            .map_err(|error| ServerOpenFailure::Terminal(Box::new(error)))
    }

    /// Opens an instance on storage that a test or benchmark prepared.
    ///
    /// # Errors
    /// Returns an error when the configuration does not fit the storage.
    #[cfg(any(test, feature = "transport-test-hooks"))]
    #[doc(hidden)]
    pub fn new_with_test_midge_and_config(
        midge: Arc<Midge>,
        runtime_config: CassieRuntimeConfig,
    ) -> Result<Self, CassieError> {
        Self::new_with_midge_and_config(midge, runtime_config)
    }

    pub(super) fn new_with_midge_and_config(
        midge: Arc<Midge>,
        runtime_config: CassieRuntimeConfig,
    ) -> Result<Self, CassieError> {
        validate_pgwire_sort_spill_storage(&runtime_config, || {
            midge.supports_local_ordered_scratch()
        })?;
        let embedding_provider = build_embedding_provider(&runtime_config)?;
        let auth_rate_limiter = Arc::new(super::auth_rate_limit::AuthRateLimiter::new(
            runtime_config.auth_user_attempts_per_minute,
            runtime_config.auth_ip_attempts_per_minute,
            runtime_config.auth_rate_limit_max_entries,
        ));
        let pgwire_workload_selectors = PgwireWorkloadSelectors::from_config(&runtime_config);
        let CassieRuntimeConfig {
            database: default_database,
            password: auth_password,
            rest_tls_cert_file,
            rest_tls_key_file,
            rest_tls_cert_pem,
            rest_tls_key_pem,
            rest_tls_acm_cert_arn,
            rest_tls_refresh_interval_ms,
            rest_external_https,
            allow_insecure_non_loopback_listen,
            limits,
            ..
        } = runtime_config;
        configure_engine_storage(&midge, &limits)?;
        let runtime = Arc::new(RuntimeState::new(limits)?);
        let vector_search_result_cache = Arc::new(Mutex::new(
            super::vector_search::VectorResultCache::default(),
        ));
        let vector_cache = Arc::downgrade(&vector_search_result_cache);
        runtime.install_shared_cache_reclaimer(move || {
            let Some(cache) = vector_cache.upgrade() else {
                return false;
            };
            let Some(mut locked) = cache.try_lock() else {
                return false;
            };
            if !locked.has_retained_capacity() {
                return false;
            }
            let retired = std::mem::take(&mut *locked);
            drop(locked);
            drop(retired);
            true
        });
        let catalog = Catalog::new();
        let catalog_publication = Arc::new(parking_lot::RecursiveRwLock::new(()));
        let publication_intent = Arc::<super::publication_intent::PublicationIntent>::default();
        let statement_resources = Arc::new(super::publication_intent::StatementResources {
            catalog_publication: Arc::clone(&catalog_publication),
            running_reads: Arc::default(),
            publication_intent: Arc::clone(&publication_intent),
            snapshot_intent: super::publication_intent::PublicationIntent::of_snapshots(),
            runtime: Arc::clone(&runtime),
            midge: Arc::clone(&midge),
            advisory_locks: Arc::default(),
        });
        let (activity, transaction_unique_waits) = ActivityRegistry::with_waits();
        Ok(Self {
            midge,
            publication_catalog: catalog.clone(),
            metadata_write_catalog: catalog.clone(),
            catalog_owner: None,
            catalog,
            catalog_publication,
            table_alteration: Arc::default(),
            publication_intent,
            statement_resources,
            temporary_schemas: Arc::default(),
            activity,
            transaction_unique_waits,
            embedding_provider,
            runtime,
            feedback_persistence_lock: Arc::new(Mutex::new(())),
            feedback_pending: Arc::default(),
            feedback_reconciliation_required: Arc::new(AtomicBool::new(false)),
            projection_hash_repair: Arc::default(),
            copy_statistics: Arc::default(),
            normalized_vector_cache: Arc::new(Mutex::new(BTreeMap::new())),
            query_embedding_cache: Arc::new(Mutex::new(BTreeMap::new())),
            vector_search_result_cache,
            auth_user: "root".to_string(),
            auth_password,
            pgwire_workload_selectors,
            bootstrap_password_hash: super::auth::LazyPasswordHash::default(),
            dummy_password_hash: super::auth::LazyPasswordHash::default(),
            auth_rate_limiter,
            default_database,
            rest_tls_cert_file,
            rest_tls_key_file,
            rest_tls_cert_pem,
            rest_tls_key_pem,
            rest_tls_acm_cert_arn,
            rest_tls_refresh_interval_ms,
            rest_external_https,
            allow_insecure_non_loopback_listen,
            started: Arc::new(AtomicBool::new(false)),
        })
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn startup(&self) -> Result<(), CassieError> {
        let started_at = Instant::now();
        let families_ready = self.midge.ensure_families_ready();
        self.runtime
            .record_storage_access("schema", true, families_ready.is_ok());
        families_ready.map_err(|error| {
            CassieError::StorageBootstrap(format!("bootstrap families: {error}"))
        })?;
        self.bootstrap_default_database_if_empty()?;
        self.midge.check_typed_index_keys()?;

        let schema_epoch = self.midge.schema_epoch();
        self.runtime
            .record_storage_access("schema", false, schema_epoch.is_ok());
        self.runtime.set_schema_epoch(
            schema_epoch
                .map_err(|error| CassieError::Storage(format!("load schema epoch: {error}")))?,
        );
        let data_epoch = self.midge.data_epoch();
        self.runtime
            .record_storage_access("data", false, data_epoch.is_ok());
        self.runtime.set_data_epoch(
            data_epoch
                .map_err(|error| CassieError::Storage(format!("load data epoch: {error}")))?,
        );
        self.run_startup_schema_cleanup()
            .map_err(|error| CassieError::Storage(format!("schema cleanup: {error}")))?;
        self.midge
            .replay_pending_schema_operations()
            .map_err(|error| CassieError::Storage(format!("schema operation recovery: {error}")))?;
        self.midge
            .replay_pending_unique_constraint_cleanups()
            .map_err(|error| {
                CassieError::Storage(format!("unique constraint cleanup recovery: {error}"))
            })?;
        self.midge
            .replay_pending_unique_constraint_publications()
            .map_err(|error| {
                CassieError::Storage(format!("unique constraint recovery: {error}"))
            })?;
        self.midge
            .replay_pending_index_publications()
            .map_err(|error| {
                CassieError::Storage(format!("index publication recovery: {error}"))
            })?;
        self.midge.upgrade_domain_index_keys()?;
        self.midge.upgrade_date_index_keys()?;
        self.midge.upgrade_typed_index_keys()?;
        self.midge
            .cleanup_vector_publication_staging()
            .map_err(|error| {
                CassieError::Storage(format!("vector publication cleanup: {error}"))
            })?;
        self.midge
            .retry_maintenance_debt()
            .map_err(|error| CassieError::Storage(format!("maintenance recovery: {error}")))?;
        let mut controls = self.runtime.query_controls(Instant::now());
        // Startup maintenance shares the configured memory allowance without a SQL statement deadline.
        controls.deadline = None;
        self.midge
            .reconcile_column_batch_indexes_at_startup(&controls.storage_request())
            .map_err(|error| CassieError::Storage(format!("column batch recovery: {error}")))?;
        self.midge
            .reconcile_fulltext_indexes()
            .map_err(CassieError::from)
            .map_err(|error| CassieError::Storage(format!("full-text recovery: {error}")))?;
        let unrepaired = self.repair_indexes_at_startup(&controls)?;

        self.hydrate_catalog()
            .map_err(|error| CassieError::Storage(format!("catalog hydration: {error}")))?;
        self.report_unrepaired_indexes(unrepaired)?;
        self.repair_stale_checks()?;
        self.bootstrap_graph_schemas()?;
        self.rebuild_outdated_indexes();
        self.retry_materialized_projection_maintenance_debt()?;
        self.retry_rollup_maintenance_debt()?;
        self.hydrate_runtime_feedback()?;
        self.runtime.mark_started();
        self.runtime.record_startup(started_at.elapsed());
        self.copy_statistics.start(self);
        self.started.store(true, Ordering::SeqCst);
        self.drop_temporary_tables_at_startup();
        Ok(())
    }

    /// Repairs the indexes that are behind their rows. One whose repair does not
    /// fit the query memory budget is left unused and returned.
    fn repair_indexes_at_startup(
        &self,
        controls: &cassie_runtime::controls::QueryExecutionControls,
    ) -> Result<Vec<UnrepairedIndex>, CassieError> {
        let mut unrepaired = self
            .midge
            .reconcile_time_series_indexes_at_startup(&controls.storage_request())
            .map_err(|error| CassieError::Storage(format!("time-series recovery: {error}")))?;
        unrepaired.extend(
            self.midge
                .reconcile_ivfflat_indexes_at_startup(&controls.storage_request())
                .map_err(|error| CassieError::Storage(format!("IVFFlat recovery: {error}")))?,
        );
        unrepaired.extend(
            self.midge
                .reconcile_hnsw_indexes_at_startup(&controls.storage_request())
                .map_err(|error| CassieError::Storage(format!("HNSW recovery: {error}")))?,
        );
        Ok(unrepaired)
    }

    pub(super) fn report_unrepaired_indexes(
        &self,
        unrepaired: Vec<UnrepairedIndex>,
    ) -> Result<(), CassieError> {
        for index in unrepaired {
            tracing::warn!(
                table = %index.collection,
                index = %index.artifact,
                reason = %index.reason,
                "the index is left unused: drop and create it again"
            );
            let generation = self.midge.collection_generation(&index.collection)?;
            self.publication_catalog.register_maintenance_debt(
                crate::catalog::MaintenanceDebtMeta::new(
                    index.collection,
                    index.artifact,
                    generation,
                    1,
                    Some(index.reason),
                ),
            );
        }
        Ok(())
    }

    fn retry_rollup_maintenance_debt(&self) -> Result<(), CassieError> {
        let sources = self
            .midge
            .list_maintenance_debt()?
            .into_iter()
            .filter(|debt| debt.artifact == "rollup")
            .map(|debt| debt.collection)
            .collect::<std::collections::BTreeSet<_>>();
        let controls = self.runtime.query_controls(std::time::Instant::now());
        for source in sources {
            crate::executor::refresh_rollups_for_source_external(self, &source, &controls)
                .map_err(|error| CassieError::Execution(error.to_string()))?;
        }
        Ok(())
    }

    fn retry_materialized_projection_maintenance_debt(&self) -> Result<(), CassieError> {
        let debts = self
            .midge
            .list_maintenance_debt()?
            .into_iter()
            .filter(|debt| debt.artifact == "materialized_projection")
            .collect::<Vec<_>>();
        for debt in debts {
            let generation = self.midge.collection_generation(&debt.collection)?;
            if generation < debt.target_generation {
                continue;
            }
            crate::executor::mark_source_projections_stale_external(self, &debt.collection)
                .map_err(|error| CassieError::Execution(error.to_string()))?;
        }
        Ok(())
    }

    fn bootstrap_default_database_if_empty(&self) -> Result<(), CassieError> {
        let databases = self
            .midge
            .list_databases()
            .map_err(|error| CassieError::Storage(format!("list databases: {error}")))?;
        if !databases.is_empty() {
            let public_schema = canonical_schema_name(&self.default_database, DEFAULT_SCHEMA);
            if !self
                .midge
                .list_namespaces_canonical()
                .iter()
                .any(|namespace| namespace.eq_ignore_ascii_case(&public_schema))
            {
                self.midge
                    .create_namespace(&public_schema)
                    .map_err(|error| {
                        CassieError::Storage(format!("bootstrap public schema: {error}"))
                    })?;
            }
            return Ok(());
        }

        if !self.midge.list_namespaces_canonical().is_empty()
            || !self.midge.list_collections().is_empty()
        {
            return Ok(());
        }

        self.midge
            .create_database(&self.default_database, None)
            .map_err(|error| CassieError::Storage(format!("bootstrap database: {error}")))?;
        self.midge
            .create_namespace(&canonical_schema_name(
                &self.default_database,
                DEFAULT_SCHEMA,
            ))
            .map_err(|error| CassieError::Storage(format!("bootstrap public schema: {error}")))?;
        Ok(())
    }

    #[must_use]
    pub fn is_started(&self) -> bool {
        self.started.load(Ordering::SeqCst)
    }

    pub fn shutdown(&self) {
        if self.started.swap(false, Ordering::SeqCst) {
            self.copy_statistics.shutdown();
            // Feedback is advisory: a failed final flush leaves it to be relearned.
            let _ = self.flush_runtime_feedback();
            self.runtime.record_shutdown();
            self.runtime.mark_shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::catalog::{IndexKind, IndexMeta};
    use crate::executor::filter::SearchContext;
    use crate::runtime::query_cache::{self, FulltextStatsCacheKey};
    use crate::types::{DataType, FieldSchema, Schema};
    use cassie_storage::adapter::{DocumentWriteBatchOptions, DocumentWriteOp, Midge};

    use super::{Cassie, CassieRuntimeConfig};

    static INDEX_PUBLICATION_FAILPOINT_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn write_cloud_fixture(cassie: &Cassie, collection: &str) -> String {
        cassie
            .midge
            .create_collection(
                collection,
                Schema {
                    fields: vec![FieldSchema {
                        name: "title".to_string(),
                        data_type: DataType::Text,
                        nullable: false,
                    }],
                },
            )
            .expect("create cloud collection");
        cassie
            .midge
            .put_document(
                collection,
                Some("sync".to_string()),
                serde_json::json!({"title": "sync"}),
            )
            .expect("write synchronous document");
        cassie
            .midge
            .apply_document_write_batch_with_options(
                collection,
                vec![DocumentWriteOp::Put {
                    id: "buffered".to_string(),
                    payload: serde_json::json!({"title": "buffered"}),
                }],
                &DocumentWriteBatchOptions::buffered(cassie.midge.write_options_buffered()),
            )
            .expect("write buffered-intent document");
        let index = IndexMeta {
            definition_semantics_version: 0,
            collection: collection.to_string(),
            name: "idx_title".to_string(),
            field: "title".to_string(),
            fields: vec!["title".to_string()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: IndexKind::Scalar,
            unique: false,
            options: std::collections::BTreeMap::new(),
        };
        let _failpoint_guard = INDEX_PUBLICATION_FAILPOINT_GUARD
            .lock()
            .expect("lock index publication failpoint");
        cassie_storage::adapter::set_index_publication_failure_point(true);
        cassie
            .midge
            .put_index(&index)
            .expect_err("interrupt cloud index publication after its prepared commit");
        cassie
            .midge
            .replay_pending_index_publications()
            .expect("recover prepared cloud index publication");
        cassie
            .midge
            .rebuild_cardinality_stats_for_collection(collection)
            .expect("write cloud maintenance metadata");
        let role = cassie
            .midge
            .get_role("root")
            .expect("load root role")
            .expect("root role");
        let token =
            crate::app::network_sessions::issue(cassie, &role).expect("write cloud REST session");
        query_cache::store_fulltext_stats(
            &cassie.midge,
            &cassie.runtime,
            FulltextStatsCacheKey {
                collection,
                field: "title",
                analyzer_key: "standard",
                schema_epoch: 1,
                data_epoch: 1,
            },
            &SearchContext::default(),
        )
        .expect("write cloud query cache");
        token
    }

    fn assert_cloud_startup_and_mutations() {
        // Arrange
        let cache =
            std::env::temp_dir().join(format!("cassie-cloud-startup-{}", uuid::Uuid::new_v4()));
        let config = CassieRuntimeConfig::default();
        let midge = Arc::new(
            Midge::new_cloud_simulated_for_test(&cache, &config.database, false)
                .expect("open simulated cloud"),
        );
        let cassie =
            Cassie::new_with_midge_and_config(Arc::clone(&midge), config).expect("create Cassie");

        // Act
        cassie.startup().expect("start cloud-backed Cassie");
        let collection = "public.cloud_documents";
        let token = write_cloud_fixture(&cassie, collection);

        // Assert
        assert!(cassie.is_started());
        assert!(cassie
            .midge
            .get_document(collection, "buffered")
            .expect("read buffered document")
            .is_some());
        assert!(cassie
            .midge
            .get_index(collection, "idx_title")
            .expect("read index")
            .is_some());
        assert_eq!(
            crate::app::network_sessions::authenticate(&cassie, &token)
                .expect("authenticate cloud session")
                .session
                .user,
            "root"
        );

        drop(cassie);
        drop(midge);
        std::fs::remove_dir_all(cache).expect("remove cloud cache");
    }

    #[test]
    fn should_support_background_cloud_storage_lifecycle() {
        // Arrange / Act / Assert
        assert_cloud_startup_and_mutations();
    }

    #[test]
    fn should_reject_strict_cloud_storage_before_creating_a_cache() {
        // Arrange
        let cache =
            std::env::temp_dir().join(format!("cassie-cloud-strict-{}", uuid::Uuid::new_v4()));
        let config = CassieRuntimeConfig::default();

        // Act
        let result = Midge::new_cloud_simulated_for_test(&cache, &config.database, true);

        // Assert
        assert!(matches!(
            result,
            Err(cassie_storage::StorageError::Unsupported(_))
        ));
        assert!(!cache.exists());
    }
}
