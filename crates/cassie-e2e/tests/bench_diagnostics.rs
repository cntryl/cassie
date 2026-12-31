// bench_diagnostics: one suite per subsystem; shared fixtures stay in support/.

#[path = "../benches/support/fixture_dir.rs"]
mod fixture_dir;
#[path = "../benches/support/performance_benchmarks.rs"]
pub mod performance_benchmarks;
#[path = "../benches/support/product_mixed.rs"]
pub mod product_mixed;

#[path = "bench_operations/artifacts/ann_recall.rs"]
mod ann_recall_validation;
#[path = "../benches/tier3_application_queries/tests.rs"]
mod application_queries;
#[path = "bench_diagnostics/column_profile.rs"]
mod column_profile;
#[path = "../benches/tier3_system_storage_modes/profiles.rs"]
pub mod column_profiles;
#[path = "bench_diagnostics/graph_topology.rs"]
mod graph_topology;
#[path = "bench_operations/artifacts/host_identity.rs"]
mod host_identity_tests;
#[path = "../benches/tier4_integration_pgwire/plan_cache/schedule.rs"]
mod plan_cache_schedule;
#[path = "bench_diagnostics/replay_index_metadata.rs"]
mod replay_index_metadata;
#[path = "bench_diagnostics/replay_mode.rs"]
mod replay_mode;
#[path = "bench_diagnostics/replay_read_ownership.rs"]
mod replay_read_ownership;
#[cfg(feature = "request-memory-test-hooks")]
#[path = "bench_diagnostics/request_memory_atomic_work.rs"]
mod request_memory_atomic_work;
#[path = "bench_diagnostics/scaling_fixtures.rs"]
mod scaling_fixtures;
use scaling_fixtures::workloads;
#[path = "bench_diagnostics/relations/semantics.rs"]
mod semantics;
#[path = "bench_diagnostics/time_series_mixed_artifacts.rs"]
mod time_series_mixed_artifacts;
#[path = "../benches/support/weighted_graph_disk_dispatch.rs"]
mod weighted_graph_disk_dispatch;
