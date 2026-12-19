use cassie::config::CassieRuntimeConfig;
use cassie_runtime::CassieError;

use super::tier6_bootstrap_config::resolve_config;
use super::workloads::{
    http_transport_context_with_config, pgwire_transport_for_context_with_config, BenchContext,
    HttpBenchContext, PgwireTransportBenchContext, ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES,
};

pub(super) const MAX_RESULT_ROWS: usize = 64;

pub(super) struct TransportFixture {
    pub(super) context: BenchContext,
    config: CassieRuntimeConfig,
}

impl TransportFixture {
    pub(super) fn prepare(
        config: CassieRuntimeConfig,
        build: impl FnOnce(CassieRuntimeConfig) -> Result<BenchContext, CassieError>,
    ) -> Result<Self, CassieError> {
        let mut config = resolve_config(config);
        config.limits.query_memory_budget_bytes = ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES;
        config.limits.max_result_rows = MAX_RESULT_ROWS;
        let context = build(config.clone())?;
        Ok(Self { context, config })
    }

    pub(super) async fn start_listeners(
        &self,
    ) -> Result<(PgwireTransportBenchContext, HttpBenchContext), CassieError> {
        let pgwire = pgwire_transport_for_context_with_config(&self.context, &self.config).await?;
        match http_transport_context_with_config(&self.context, &self.config).await {
            Ok(http) => Ok((pgwire, http)),
            Err(error) => {
                let _ = pgwire.shutdown().await;
                Err(error)
            }
        }
    }
}
