#[path = "../../benches/support/owned_benchmark_storage.rs"]
mod owned_benchmark_storage;
#[path = "../../benches/support/workloads.rs"]
pub(super) mod workloads;

#[path = "scaling_fixtures/analytics.rs"]
mod analytics;
#[path = "../../benches/support/ann_recall.rs"]
mod ann_recall;

#[path = "scaling_fixtures/ann_recall_tests.rs"]
mod ann_recall_tests;
#[path = "scaling_fixtures/column.rs"]
mod column;
#[path = "scaling_fixtures/http.rs"]
mod http;
#[path = "scaling_fixtures/pgwire.rs"]
mod pgwire;
#[path = "scaling_fixtures/scalar.rs"]
mod scalar;
#[path = "scaling_fixtures/shared_query.rs"]
mod shared_query;
#[path = "scaling_fixtures/startup.rs"]
mod startup;
#[path = "scaling_fixtures/tier2_column_codec.rs"]
mod tier2_column_codec;
#[path = "scaling_fixtures/transport.rs"]
mod transport;
#[path = "../../benches/tier5_scaling_transport/fixture.rs"]
mod transport_fixture;

#[path = "scaling_fixtures/tier6_bootstrap.rs"]
mod tier6_bootstrap;
#[path = "../../benches/support/tier6_bootstrap_config.rs"]
mod tier6_bootstrap_config;
#[path = "../../benches/tier6_soak_indexed_recovery/fixture.rs"]
mod tier6_indexed_fixture;
#[path = "../../benches/tier6_soak_transport/fixture.rs"]
mod tier6_transport_fixture;
