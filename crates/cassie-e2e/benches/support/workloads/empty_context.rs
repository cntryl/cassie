#![allow(dead_code, unused_imports)]

use std::future::{ready, Ready};
use std::path::PathBuf;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie_runtime::CassieError;

use super::context::{
    benchmark_data_dir_for_mode, configure_benchmark_environment, BenchContext,
    BenchmarkStorageMode, ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES,
};

pub fn empty_context(label: &str) -> Ready<Result<BenchContext, CassieError>> {
    ready(empty_context_with_config(
        label,
        BenchmarkStorageMode::Default,
        |_| {},
    ))
}

pub fn empty_context_with_temp_budget(
    label: &str,
    dataset_rows: usize,
) -> Ready<Result<BenchContext, CassieError>> {
    ready(empty_context_with_config(
        label,
        BenchmarkStorageMode::Default,
        |config| {
            config.limits.max_result_rows = dataset_rows;
            config.limits.query_memory_budget_bytes = ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES;
        },
    ))
}

pub fn empty_disk_context_with_temp_budget(
    label: &str,
    dataset_rows: usize,
    query_memory_budget_bytes: usize,
) -> Ready<Result<BenchContext, CassieError>> {
    ready(empty_context_with_config(
        label,
        BenchmarkStorageMode::Disk,
        |config| set_disk_temp_limits(config, dataset_rows, query_memory_budget_bytes),
    ))
}

/// Opens a disk-backed product fixture with the same credentials its pgwire clients use.
///
/// # Errors
/// Returns configuration, storage or engine startup errors.
pub fn empty_product_pgwire_context(
    label: &str,
    dataset_rows: usize,
    query_memory_budget_bytes: usize,
) -> Result<(BenchContext, CassieRuntimeConfig), CassieError> {
    let (dir, incoming) = fixture_environment(label, BenchmarkStorageMode::Disk)?;
    let mut config = super::tier4_network::resolve_tier4_fixture_config(incoming);
    set_disk_temp_limits(&mut config, dataset_rows, query_memory_budget_bytes);
    let context = open_empty(dir, config.clone())?;
    Ok((context, config))
}

fn set_disk_temp_limits(
    config: &mut CassieRuntimeConfig,
    dataset_rows: usize,
    query_memory_budget_bytes: usize,
) {
    config.limits.max_result_rows = dataset_rows;
    config.limits.query_memory_budget_bytes = query_memory_budget_bytes;
    config.limits.query_timeout_ms = 0;
}

pub(super) fn empty_context_with_config(
    label: &str,
    storage_mode: BenchmarkStorageMode,
    configure: impl FnOnce(&mut CassieRuntimeConfig),
) -> Result<BenchContext, CassieError> {
    let (dir, mut config) = fixture_environment(label, storage_mode)?;
    configure(&mut config);
    open_empty(dir, config)
}

fn fixture_environment(
    label: &str,
    storage_mode: BenchmarkStorageMode,
) -> Result<(PathBuf, CassieRuntimeConfig), CassieError> {
    configure_benchmark_environment();
    if matches!(storage_mode, BenchmarkStorageMode::Disk) {
        std::env::set_var("CASSIE_STORAGE_MODE", "local");
    }
    let dir = benchmark_data_dir_for_mode(label, storage_mode);
    let config = CassieRuntimeConfig::from_env()
        .map_err(|error| CassieError::Configuration(error.to_string()))?;
    Ok((dir, config))
}

fn open_empty(dir: PathBuf, config: CassieRuntimeConfig) -> Result<BenchContext, CassieError> {
    let cassie = Cassie::new_with_data_dir_and_config(dir.clone(), config)?;
    BenchContext::start(cassie, dir)
}
