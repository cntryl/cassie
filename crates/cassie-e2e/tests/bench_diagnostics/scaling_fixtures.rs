#[path = "../../benches/support/fixture_dir.rs"]
mod fixture_dir;
#[path = "../../benches/tier5_scaling_query/owned_fixture.rs"]
mod owned_fixture;
#[path = "../../benches/support/workloads.rs"]
mod workloads;

#[path = "scaling_fixtures/analytics.rs"]
mod analytics;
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
#[path = "scaling_fixtures/transport.rs"]
mod transport;
#[path = "../../benches/tier5_scaling_transport/fixture.rs"]
mod transport_fixture;
