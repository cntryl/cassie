use std::fmt;
use std::time::Duration;

use super::auth::LazyPasswordHash;
use super::auth_rate_limit::AuthRateLimiter;
use super::iam_roles::PgwireWorkloadSelectors;
use super::vector_search::VectorResultCache;
use super::{
    Arc, AtomicBool, BTreeMap, Catalog, Midge, Mutex, NormalizedVectorCacheEntry,
    NormalizedVectorCacheKey, QueryEmbeddingCacheKey, RuntimeState, Serialize,
};
use crate::embeddings::EmbeddingProvider;
use cassie_runtime::controls::QueryExecutionControls;

/// Interval at which an analysis that waits for a schema change re-checks
/// cancellation and deadline. The end of the change wakes it at once.
const ANALYSIS_WAIT_SLICE: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, Serialize)]
pub struct CassieRuntimeConfigState {
    pub pgwire_listen: String,
    pub rest_listen: String,
}

/// Passive REST TLS deployment settings for the HTTP adapter.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct RestTlsOptions<'a> {
    pub certificate_path: Option<&'a str>,
    pub private_key_path: Option<&'a str>,
    pub certificate_pem: Option<&'a str>,
    pub private_key_pem: Option<&'a str>,
    pub acm_cert_arn: Option<&'a str>,
    pub refresh_interval_ms: u64,
    pub external_https: bool,
    pub allow_insecure_non_loopback: bool,
}

impl fmt::Debug for RestTlsOptions<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RestTlsOptions")
            .field("files_configured", &self.certificate_path.is_some())
            .field("pem_configured", &self.certificate_pem.is_some())
            .field("acm_configured", &self.acm_cert_arn.is_some())
            .field("refresh_interval_ms", &self.refresh_interval_ms)
            .field("external_https", &self.external_https)
            .field(
                "allow_insecure_non_loopback",
                &self.allow_insecure_non_loopback,
            )
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct Cassie {
    pub midge: Arc<Midge>,
    pub catalog: Catalog,
    /// Current publication authority survives temporary query catalog scopes.
    pub(crate) publication_catalog: Catalog,
    /// Runtime side effects target the existing mutable transaction stage or Main.
    pub(crate) metadata_write_catalog: Catalog,
    /// Every alias of a controlled descriptor catalog retains its admitted owner.
    pub(crate) catalog_owner: Option<Arc<crate::catalog::ControlledCatalogSnapshot>>,
    /// Read recursion lets post-commit maintenance re-enter a statement's
    /// retained publication snapshot while a writer is waiting.
    pub(crate) catalog_publication: Arc<parking_lot::RecursiveRwLock<()>>,
    /// Keeps COMMIT of staged rows apart from an `ALTER TABLE` that publishes as
    /// it runs. Taken after `catalog_publication`, before any storage write gate.
    pub(crate) table_alteration: Arc<super::table_alteration::TableAlteration>,
    /// Lets a writer waiting for `catalog_publication` hold back new statements.
    pub(crate) publication_intent: Arc<super::publication_intent::PublicationIntent>,
    pub(crate) statement_resources: Arc<super::publication_intent::StatementResources>,
    pub(crate) temporary_schemas: Arc<super::temporary_tables::TemporarySchemas>,
    pub(crate) transaction_unique_waits: Arc<super::TransactionUniqueWaits>,
    pub(crate) activity: Arc<super::session_activity::ActivityRegistry>,
    pub embedding_provider: Arc<dyn EmbeddingProvider>,
    pub(crate) runtime: Arc<RuntimeState>,
    pub(super) feedback_persistence_lock: Arc<Mutex<()>>,
    /// Feedback changed by reads and not yet persisted; see `feedback_pending`.
    pub(super) feedback_pending: Arc<Mutex<super::feedback_pending::PendingFeedback>>,
    pub(super) feedback_reconciliation_required: Arc<AtomicBool>,
    pub(super) projection_hash_repair: Arc<super::projection_hash_repair::ProjectionHashRepair>,
    pub(super) copy_statistics: Arc<super::copy_statistics::CopyStatistics>,
    pub(super) normalized_vector_cache:
        Arc<Mutex<BTreeMap<NormalizedVectorCacheKey, Arc<NormalizedVectorCacheEntry>>>>,
    pub(super) query_embedding_cache: Arc<Mutex<BTreeMap<QueryEmbeddingCacheKey, Arc<Vec<f32>>>>>,
    pub(super) vector_search_result_cache: Arc<Mutex<VectorResultCache>>,
    pub(crate) auth_user: String,
    pub(crate) auth_password: String,
    pub(super) pgwire_workload_selectors: PgwireWorkloadSelectors,
    pub(crate) bootstrap_password_hash: LazyPasswordHash,
    pub(crate) dummy_password_hash: LazyPasswordHash,
    pub(crate) auth_rate_limiter: Arc<AuthRateLimiter>,
    pub(crate) default_database: String,
    pub(crate) rest_tls_cert_file: Option<String>,
    pub(crate) rest_tls_key_file: Option<String>,
    pub(crate) rest_tls_cert_pem: Option<String>,
    pub(crate) rest_tls_key_pem: Option<String>,
    pub(crate) rest_tls_acm_cert_arn: Option<String>,
    pub(crate) rest_tls_refresh_interval_ms: u64,
    pub(crate) rest_external_https: bool,
    pub(crate) allow_insecure_non_loopback_listen: bool,
    pub started: Arc<AtomicBool>,
}

impl Cassie {
    /// Holds the catalog against publication, unless a schema change publishes
    /// now. An analysis on a network thread needs this guard, because it must
    /// not wait there for the end of an index build.
    #[doc(hidden)]
    #[must_use]
    pub fn try_hold_catalog_publication(
        &self,
    ) -> Option<parking_lot::RecursiveRwLockReadGuard<'_, ()>> {
        self.catalog_publication.try_read()
    }

    /// Runs an inspection against the admitted transaction catalog view. It
    /// blocks the thread while a schema change publishes.
    ///
    /// # Errors
    ///
    /// Returns an error when the statement is interrupted, or when descriptor
    /// admission or the inspection fails.
    #[doc(hidden)]
    pub fn with_transaction_analysis_view<T, E>(
        &self,
        session: &crate::app::CassieSession,
        controls: &QueryExecutionControls,
        inspect: impl FnOnce(&Cassie) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<cassie_runtime::CassieError>,
    {
        let _publication = loop {
            controls.check_interruption()?;
            if let Some(guard) = self.catalog_publication.try_read_for(ANALYSIS_WAIT_SLICE) {
                break guard;
            }
        };
        let descriptor_owner = session
            .command_descriptor_snapshot(&self.publication_catalog, controls)
            .map_err(E::from)?;
        let catalog_overlay = session.transaction_catalog_overlay();
        let mut scoped_cassie = self.clone();
        scoped_cassie.catalog_owner.clone_from(&descriptor_owner);
        scoped_cassie.metadata_write_catalog = session
            .transaction_catalog_overlay()
            .unwrap_or_else(|| self.publication_catalog.clone());
        scoped_cassie.catalog = self.publication_catalog.clone();
        if let Some(owner) = &descriptor_owner {
            scoped_cassie.catalog = owner.catalog().clone();
        } else if let Some(catalog) = catalog_overlay.as_ref() {
            scoped_cassie.catalog = catalog.clone();
        }
        inspect(&scoped_cassie)
    }

    /// Returns the configured default database name.
    #[must_use]
    #[doc(hidden)]
    pub fn default_database(&self) -> &str {
        &self.default_database
    }

    /// Returns the configured unauthenticated network principal name.
    #[must_use]
    #[doc(hidden)]
    pub fn default_network_user(&self) -> &str {
        &self.auth_user
    }

    /// Returns the runtime service used by the network adapters.
    #[must_use]
    #[doc(hidden)]
    pub fn runtime(&self) -> &Arc<RuntimeState> {
        &self.runtime
    }

    /// Reports whether the REST listener has a configured TLS identity.
    #[must_use]
    pub fn rest_tls_enabled(&self) -> bool {
        self.rest_tls_cert_file.is_some()
            || self.rest_tls_cert_pem.is_some()
            || self.rest_tls_acm_cert_arn.is_some()
    }

    /// Reports whether direct TLS or the explicit external-HTTPS deployment
    /// contract requires secure browser response attributes.
    #[must_use]
    pub fn rest_secure_transport(&self, direct_tls: bool) -> bool {
        direct_tls || self.rest_external_https
    }

    /// Returns passive REST TLS settings without loading key material.
    #[must_use]
    #[doc(hidden)]
    pub fn rest_tls_options(&self) -> RestTlsOptions<'_> {
        RestTlsOptions {
            certificate_path: self.rest_tls_cert_file.as_deref(),
            private_key_path: self.rest_tls_key_file.as_deref(),
            certificate_pem: self.rest_tls_cert_pem.as_deref(),
            private_key_pem: self.rest_tls_key_pem.as_deref(),
            acm_cert_arn: self.rest_tls_acm_cert_arn.as_deref(),
            refresh_interval_ms: self.rest_tls_refresh_interval_ms,
            external_https: self.rest_external_https,
            allow_insecure_non_loopback: self.allow_insecure_non_loopback_listen,
        }
    }
}
