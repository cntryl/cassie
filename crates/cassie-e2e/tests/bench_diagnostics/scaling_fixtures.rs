#[path = "../../benches/tier5_scaling_query/column_fixture.rs"]
mod column_fixture;
#[path = "../../benches/support/fixture_dir.rs"]
mod fixture_dir;
#[path = "../../benches/support/pgwire_listener.rs"]
mod pgwire_listener;
#[path = "../../benches/support/workloads.rs"]
mod workloads;

#[path = "scaling_fixtures/column.rs"]
mod column;
#[path = "scaling_fixtures/pgwire.rs"]
mod pgwire;
