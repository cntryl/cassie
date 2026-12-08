#[path = "../../benches/tier5_scaling_query/column_fixture.rs"]
mod column_fixture;
#[path = "../../benches/support/fixture_dir.rs"]
mod fixture_dir;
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
