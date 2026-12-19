use std::path::PathBuf;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie_runtime::CassieError;
use cassie_test_support::support_sql::with_test_root_password;
use tokio::runtime::Runtime;

use super::owned_benchmark_storage::OwnedBenchmarkStorage;
use super::workloads::{
    assert_scaling_resource_bounds, http_transport_context_with_config,
    pgwire_transport_client_pool, pgwire_transport_for_context_with_config,
    wait_for_pgwire_session_cleanup, BenchContext, GeneratedHttpTlsMaterial, HttpBenchContext,
    PgwireClientPool, PgwireTransportBenchContext,
};

pub(super) struct TransportListeners {
    pub(super) pgwire: bool,
    pub(super) http: bool,
    pub(super) pool_clients: Option<usize>,
}

pub(super) struct TransportFixture<'runtime> {
    runtime: &'runtime Runtime,
    generated_http_tls: Option<GeneratedHttpTlsMaterial>,
    pub(super) pgwire: Option<PgwireTransportBenchContext>,
    pub(super) client_pool: Option<PgwireClientPool>,
    pub(super) http: Option<HttpBenchContext>,
    pub(super) storage: OwnedBenchmarkStorage,
}

impl<'runtime> TransportFixture<'runtime> {
    pub(super) fn prepare(
        runtime: &'runtime Runtime,
        path: PathBuf,
        generated_http_tls: Option<GeneratedHttpTlsMaterial>,
        build: impl FnOnce(PathBuf, &mut dyn FnMut(&Cassie)) -> Result<BenchContext, CassieError>,
    ) -> Result<Self, CassieError> {
        let storage = OwnedBenchmarkStorage::prepare(path, build)?;
        Ok(Self {
            runtime,
            generated_http_tls,
            pgwire: None,
            client_pool: None,
            http: None,
            storage,
        })
    }

    pub(super) fn prepare_networked(
        runtime: &'runtime Runtime,
        path: PathBuf,
        generated_http_tls: Option<GeneratedHttpTlsMaterial>,
        config: CassieRuntimeConfig,
        listeners: &TransportListeners,
        build: impl FnOnce(
            PathBuf,
            CassieRuntimeConfig,
            &mut dyn FnMut(&Cassie),
        ) -> Result<BenchContext, CassieError>,
    ) -> Result<Self, CassieError> {
        let config = if config.password.is_empty() {
            with_test_root_password(config)
        } else {
            config
        };
        let mut fixture =
            Self::prepare(runtime, path, generated_http_tls, |path, observe_open| {
                build(path, config.clone(), observe_open)
            })?;
        let context = fixture.storage.context();
        if listeners.pgwire || listeners.pool_clients.is_some() {
            let pgwire =
                runtime.block_on(pgwire_transport_for_context_with_config(context, &config))?;
            fixture.pgwire = Some(pgwire);
            if let Some(clients) = listeners.pool_clients {
                let pgwire = fixture
                    .pgwire
                    .as_ref()
                    .expect("client sweep pgwire listener");
                fixture.client_pool =
                    Some(runtime.block_on(pgwire_transport_client_pool(pgwire, clients))?);
            }
        }
        if listeners.http {
            fixture.http =
                Some(runtime.block_on(http_transport_context_with_config(context, &config))?);
        }
        Ok(fixture)
    }

    fn shutdown_transports(&mut self) -> Result<(), CassieError> {
        if self.http.is_none() && self.client_pool.is_none() && self.pgwire.is_none() {
            return Ok(());
        }
        self.runtime.block_on(async {
            let mut result = Ok(());
            if let Some(http) = self.http.take() {
                result = result.and(http.shutdown().await);
            }
            if let Some(client_pool) = self.client_pool.take() {
                result = result.and(client_pool.shutdown().await);
            }
            if let Some(pgwire) = self.pgwire.take() {
                result = result.and(pgwire.shutdown().await);
            }
            result
        })
    }

    pub(super) fn shutdown(mut self) -> Result<(), CassieError> {
        self.shutdown_transports()?;
        let context = self.storage.context();
        self.runtime
            .block_on(wait_for_pgwire_session_cleanup(context));
        assert_scaling_resource_bounds(context);
        let metrics = context.cassie.metrics();
        assert_eq!(metrics["runtime"]["running_queries"].as_u64(), Some(0));
        assert_eq!(
            metrics["runtime"]["active_operator_workers"].as_u64(),
            Some(0)
        );
        assert_eq!(metrics["pgwire"]["active_sessions"].as_u64(), Some(0));
        if let Some(material) = self.generated_http_tls.take() {
            material.cleanup()?;
        }
        self.storage.close()
    }
}

impl Drop for TransportFixture<'_> {
    fn drop(&mut self) {
        // The synchronous benchmark owns this fixture outside block_on.
        if let Err(error) = self.shutdown_transports() {
            tracing::warn!(%error, "Transport fixture listeners did not shut down cleanly");
        }
    }
}
