use std::path::PathBuf;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie_runtime::CassieError;

use super::{
    benchmark_data_dir_for_mode, configure_benchmark_environment, configure_scalar_runtime,
    prepare_collection, BenchContext, BenchIndexOptions, BenchmarkStorageMode,
};

pub(super) fn context_with_index_options(
    label: &str,
    dataset_rows: usize,
    index_options: BenchIndexOptions,
) -> Result<BenchContext, CassieError> {
    context_with_index_options_and_runtime(
        label,
        dataset_rows,
        index_options,
        BenchmarkStorageMode::Default,
        |_| {},
    )
}

pub(super) fn context_with_index_options_and_runtime(
    label: &str,
    dataset_rows: usize,
    index_options: BenchIndexOptions,
    storage_mode: BenchmarkStorageMode,
    configure: impl FnOnce(&mut CassieRuntimeConfig),
) -> Result<BenchContext, CassieError> {
    configure_benchmark_environment();
    if matches!(storage_mode, BenchmarkStorageMode::Disk) {
        std::env::set_var("CASSIE_STORAGE_MODE", "local");
    }
    let dir = benchmark_data_dir_for_mode(label, storage_mode);

    context_with_index_options_in_dir(dir, dataset_rows, index_options, configure)
}

pub(super) fn context_with_index_options_in_dir(
    dir: PathBuf,
    dataset_rows: usize,
    index_options: BenchIndexOptions,
    configure: impl FnOnce(&mut CassieRuntimeConfig),
) -> Result<BenchContext, CassieError> {
    context_with_index_options_in_dir_observing_open(
        dir,
        dataset_rows,
        index_options,
        configure,
        |_| {},
    )
}

pub(super) fn context_with_index_options_in_dir_observing_open(
    dir: PathBuf,
    dataset_rows: usize,
    index_options: BenchIndexOptions,
    configure: impl FnOnce(&mut CassieRuntimeConfig),
    observe_open: impl FnOnce(&Cassie),
) -> Result<BenchContext, CassieError> {
    let mut config = CassieRuntimeConfig::from_env()
        .map_err(|error| CassieError::Configuration(error.to_string()))?;
    configure(&mut config);
    context_with_index_options_in_dir_configured(
        dir,
        dataset_rows,
        index_options,
        config,
        observe_open,
    )
}

pub(in super::super) fn context_with_index_options_in_dir_configured(
    dir: PathBuf,
    dataset_rows: usize,
    index_options: BenchIndexOptions,
    config: CassieRuntimeConfig,
    observe_open: impl FnOnce(&Cassie),
) -> Result<BenchContext, CassieError> {
    let cassie = Cassie::new_with_data_dir_and_config(&dir, config)?;
    observe_open(&cassie);
    let ctx = BenchContext::start(cassie, dir)?;
    prepare_collection(&ctx, dataset_rows, index_options)?;
    Ok(ctx)
}

pub fn scalar_context_in_dir_with_config(
    path: PathBuf,
    dataset_rows: usize,
    query_memory_budget_bytes: usize,
    max_result_rows: usize,
    mut config: CassieRuntimeConfig,
    observe_open: impl FnOnce(&Cassie),
) -> Result<BenchContext, CassieError> {
    configure_scalar_runtime(
        &mut config,
        query_memory_budget_bytes,
        max_result_rows,
        None,
    );
    context_with_index_options_in_dir_configured(
        path,
        dataset_rows,
        BenchIndexOptions::scalar(),
        config,
        observe_open,
    )
}
