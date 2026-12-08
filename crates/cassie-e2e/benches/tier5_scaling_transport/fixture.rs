use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cassie::app::{Cassie, CassieError};
use cassie::midge::adapter::Midge;
use tokio::runtime::Runtime;

use super::workloads::{
    assert_scaling_resource_bounds, wait_for_pgwire_session_cleanup, BenchContext,
    GeneratedHttpTlsMaterial, HttpBenchContext, PgwireClientPool, PgwireTransportBenchContext,
};

pub(super) struct TransportFixture<'runtime> {
    runtime: &'runtime Runtime,
    generated_http_tls: Option<GeneratedHttpTlsMaterial>,
    pub(super) pgwire: Option<PgwireTransportBenchContext>,
    pub(super) client_pool: Option<PgwireClientPool>,
    pub(super) http: Option<HttpBenchContext>,
    pub(super) storage: TransportStorage,
}

impl<'runtime> TransportFixture<'runtime> {
    pub(super) fn prepare(
        runtime: &'runtime Runtime,
        path: PathBuf,
        generated_http_tls: Option<GeneratedHttpTlsMaterial>,
        build: impl FnOnce(PathBuf, &mut dyn FnMut(&Cassie)) -> Result<BenchContext, CassieError>,
    ) -> Result<Self, CassieError> {
        let mut storage = TransportStorage {
            path: Some(path.clone()),
            context: None,
            native: None,
        };
        // Keep native storage reachable if scalar startup or index preparation fails.
        let context = build(path, &mut |cassie| {
            storage.native = Some(Arc::clone(&cassie.midge));
        })?;
        storage.context = Some(context);
        Ok(Self {
            runtime,
            generated_http_tls,
            pgwire: None,
            client_pool: None,
            http: None,
            storage,
        })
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

pub(super) struct TransportStorage {
    path: Option<PathBuf>,
    context: Option<BenchContext>,
    native: Option<Arc<Midge>>,
}

impl TransportStorage {
    pub(super) fn context(&self) -> &BenchContext {
        self.context.as_ref().expect("prepared transport storage")
    }

    fn close(&mut self) -> Result<(), CassieError> {
        let Some(path) = self.path.take() else {
            return Ok(());
        };
        if let Some(context) = self.context.take() {
            context.cassie.shutdown();
            drop(context);
        }
        let (removal, phase) = if let Some(storage) = self.native.take() {
            // A timed-out listener can still have a connection dropping its storage owner.
            storage
                .shutdown_owned_for_test(Duration::from_secs(5))
                .map_err(|error| {
                    CassieError::Execution(format!(
                        "could not shut down native transport storage at {}: {error}",
                        path.display()
                    ))
                })?;
            (std::fs::remove_dir_all(&path), "after native shutdown")
        } else {
            // A constructor error can leave native files before the observer runs.
            (
                std::fs::remove_dir(&path),
                "before observing native storage",
            )
        };
        match removal {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(CassieError::Execution(format!(
                "retained transport directory {} {phase} ({error})",
                path.display()
            ))),
        }
    }
}

impl Drop for TransportStorage {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            tracing::warn!(%error, "Transport fixture storage cleanup failed");
        }
    }
}
