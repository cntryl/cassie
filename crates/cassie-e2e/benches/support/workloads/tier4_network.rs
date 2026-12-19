//! Resolve one authenticated configuration for a Tier 4 fixture and its clients.

use cassie::config::CassieRuntimeConfig;
use cassie_runtime::CassieError;
use cassie_test_support::support_sql::with_test_root_password;

use super::context::{
    benchmark_data_dir, configure_benchmark_environment, configure_scalar_runtime,
    context_with_index_options_in_dir_configured, BenchContext, BenchIndexOptions,
    ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES, LARGE_ANALYTICAL_BENCHMARK_QUERY_TIMEOUT_MS,
};
use super::mock_tei_context::mock_tei_context_with_config;

#[derive(Clone, Copy)]
pub enum Tier4NetworkFixture {
    Pgwire,
    Http,
    Comparison,
}

#[must_use]
pub fn resolve_tier4_fixture_config(config: CassieRuntimeConfig) -> CassieRuntimeConfig {
    if config.password.is_empty() {
        with_test_root_password(config)
    } else {
        config
    }
}

/// # Errors
/// Returns the fixture configuration, native open, or workload seeding error.
pub fn tier4_network_fixture(
    label: &str,
    rows: usize,
    shape: Tier4NetworkFixture,
) -> Result<(BenchContext, CassieRuntimeConfig), CassieError> {
    configure_benchmark_environment();
    let incoming = CassieRuntimeConfig::from_env()
        .map_err(|error| CassieError::Configuration(error.to_string()))?;
    let mut config = resolve_tier4_fixture_config(incoming);
    let indexes = match shape {
        Tier4NetworkFixture::Pgwire => {
            configure_scalar_runtime(
                &mut config,
                ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES,
                rows,
                Some(LARGE_ANALYTICAL_BENCHMARK_QUERY_TIMEOUT_MS),
            );
            BenchIndexOptions::scalar()
        }
        Tier4NetworkFixture::Http => {
            return mock_tei_context_with_config(label, rows, rows, config);
        }
        Tier4NetworkFixture::Comparison => BenchIndexOptions::full(),
    };
    let context = context_with_index_options_in_dir_configured(
        benchmark_data_dir(label),
        rows,
        indexes,
        config.clone(),
        |_| {},
    )?;
    Ok((context, config))
}
