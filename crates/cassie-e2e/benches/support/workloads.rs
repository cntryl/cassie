#![allow(dead_code, unused_imports)]

#[path = "workloads/bound_sql.rs"]
mod bound_sql;
#[path = "workloads/column_codec_context.rs"]
mod column_codec_context;
#[path = "workloads/context.rs"]
mod context;
#[path = "workloads/document_batches.rs"]
mod document_batches;
#[path = "workloads/empty_context.rs"]
mod empty_context;
#[path = "workloads/hotpath.rs"]
mod hotpath;
#[path = "workloads/http.rs"]
mod http;
#[path = "workloads/join_context.rs"]
mod join_context;
#[path = "workloads/lifecycle.rs"]
mod lifecycle;
#[path = "workloads/mock_tei.rs"]
mod mock_tei;
#[path = "workloads/mock_tei_context.rs"]
mod mock_tei_context;
#[path = "workloads/pgwire.rs"]
mod pgwire;
#[path = "pgwire_listener.rs"]
pub(crate) mod pgwire_listener;
#[path = "workloads/qualified_operator_parser.rs"]
mod qualified_operator_parser;
#[path = "workloads/scaling.rs"]
mod scaling;
#[path = "workloads/scaling_legacy.rs"]
mod scaling_legacy;
#[path = "workloads/sql.rs"]
mod sql;
#[path = "workloads/subsystem.rs"]
mod subsystem;
#[path = "workloads/system.rs"]
mod system;
#[path = "workloads/tier3.rs"]
mod tier3;
#[path = "workloads/tier3_query_fixture.rs"]
mod tier3_query_fixture;
#[path = "workloads/tier4_network.rs"]
mod tier4_network;

pub use bound_sql::{
    plan_cache_miss as bound_plan_cache_miss, recursive_cte as bound_recursive_cte,
    time_series_window as bound_time_series_window, BoundBenchmarkSql,
};
pub use column_codec_context::*;
pub(crate) use context::configure_benchmark_environment;
pub use context::{
    benchmark_data_dir, column_batch_context, column_batch_context_in_dir,
    column_batch_context_with_limits, context, disk_context_with_temp_budget,
    execution_result_cache_context, lifecycle_disk_context_with_temp_budget, recursive_cte_context,
    replay_context, runtime, scalar_context, scalar_context_in_dir,
    scalar_context_in_dir_with_config, scalar_context_with_query_timeout, time_series_context,
    time_series_disk_context_with_temp_budget, unindexed_context,
    unindexed_context_with_query_timeout, unindexed_disk_context_with_temp_budget,
    worker_scaling_context, BenchContext, ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES,
    LARGE_ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES, LARGE_ANALYTICAL_BENCHMARK_QUERY_TIMEOUT_MS,
    LARGE_RECURSIVE_CTE_BENCHMARK_QUERY_MEMORY_BYTES,
    LARGE_RECURSIVE_CTE_BENCHMARK_RESOURCE_PROFILE,
};
pub use document_batches::{bench_document_write_batch_ranges, BENCH_DOCUMENT_WRITE_BATCH_ROWS};
pub use empty_context::{
    empty_context, empty_context_with_temp_budget, empty_disk_context_with_temp_budget,
    empty_product_pgwire_context,
};
pub use hotpath::*;
pub use http::*;
pub use join_context::*;
pub use lifecycle::*;
pub use mock_tei_context::context_with_mock_tei_embeddings;
pub use pgwire::*;
pub use qualified_operator_parser::QualifiedOperatorParserFixture;
pub use scaling::*;
pub use scaling_legacy::*;
pub use sql::*;
pub use subsystem::*;
pub use system::*;
pub use tier3::*;
pub use tier3_query_fixture::*;

pub use tier4_network::*;
