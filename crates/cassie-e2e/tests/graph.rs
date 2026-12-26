// graph: one suite per subsystem; shared fixtures stay in support/.

use cassie_test_support::support_composite_types;
use cassie_test_support::support_pgwire;
use cassie_test_support::support_sql;
use cassie_test_support::support_sql_fixture;
use cassie_test_support::support_type_metadata_contract;

#[path = "support/graph_oracle/mod.rs"]
mod graph_oracle;
#[path = "support/graph_view_fixture.rs"]
mod graph_view_fixture;

#[path = "graph_types/argument_binding.rs"]
mod argument_binding;
#[path = "graph_weighted/arguments.rs"]
mod arguments;
#[path = "graph_weighted/binding.rs"]
mod binding;
#[path = "graph_table/cancellation.rs"]
mod cancellation;
#[path = "graph_types/catalog.rs"]
mod catalog;
#[path = "graph_types/clone_clients.rs"]
mod clone_clients;
#[path = "graph_types/clone_restart.rs"]
mod clone_restart;
#[path = "graph_types/clone_workflow.rs"]
mod clone_workflow;
#[path = "graph_table/composition.rs"]
mod composition;
#[path = "graph_types/constructors.rs"]
mod constructors;
#[path = "graph_weighted/cost_limits.rs"]
mod cost_limits;
#[path = "graph_guide/coverage.rs"]
mod coverage;
#[path = "graph_table/cte_view_dependencies.rs"]
mod cte_view_dependencies;
#[path = "graph_table/database_scope.rs"]
mod database_scope;
#[path = "graph_types/driver.rs"]
mod driver;
#[path = "graph_types/driver_sqlx.rs"]
mod driver_sqlx;
#[path = "graph_table/endpoint_indexes.rs"]
mod endpoint_indexes;
#[path = "graph_table/exact_reads.rs"]
mod exact_reads;
#[path = "graph_guide/examples.rs"]
mod examples;
#[path = "graph_table/fast_reads.rs"]
mod fast_reads;
#[path = "graph_types/fixture.rs"]
mod fixture;
#[path = "graph_table/cost_curves.rs"]
mod graph_table_cost_curves;
#[path = "graph_table/matrix.rs"]
mod graph_table_matrix;
#[path = "graph_table/paths.rs"]
mod graph_table_paths;
#[path = "graph_table/resources.rs"]
mod graph_table_resources;
#[path = "graph_table/transactions.rs"]
mod graph_table_transactions;
#[path = "graph_table/variants.rs"]
mod graph_table_variants;
#[path = "graph_table/wire.rs"]
mod graph_table_wire;
#[path = "graph_table/world.rs"]
mod graph_table_world;
#[path = "graph_types/paths.rs"]
mod graph_types_paths;
#[path = "graph_types/wire.rs"]
mod graph_types_wire;
#[path = "graph_weighted/cost_curves.rs"]
mod graph_weighted_cost_curves;
#[path = "graph_weighted/matrix.rs"]
mod graph_weighted_matrix;
#[path = "graph_weighted/resources.rs"]
mod graph_weighted_resources;
#[path = "graph_weighted/transactions.rs"]
mod graph_weighted_transactions;
#[path = "graph_weighted/variants.rs"]
mod graph_weighted_variants;
#[path = "graph_weighted/world.rs"]
mod graph_weighted_world;
#[path = "graph_guide/guide.rs"]
mod guide;
#[path = "graph_types/identity_access.rs"]
mod identity_access;
#[path = "graph_types/identity_corrections.rs"]
mod identity_corrections;
#[path = "graph_types/identity_fixture.rs"]
mod identity_fixture;
#[path = "graph_types/identity_matrix.rs"]
mod identity_matrix;
#[path = "graph_types/identity_restart.rs"]
mod identity_restart;
#[path = "graph_types/images.rs"]
mod images;
#[path = "graph_table/label_properties.rs"]
mod label_properties;
#[path = "graph_weighted/lazy_reads.rs"]
mod lazy_reads;
#[path = "graph_weighted/mixed_mappings.rs"]
mod mixed_mappings;
#[path = "graph_weighted/oracle.rs"]
mod oracle;
#[path = "graph_table/overlay_probes.rs"]
mod overlay_probes;
#[path = "graph_types/parameter_functions.rs"]
mod parameter_functions;
#[path = "graph_table/path_match_identity.rs"]
mod path_match_identity;
#[path = "graph_table/persistence.rs"]
mod persistence;
#[path = "graph_table/portal_preflight.rs"]
mod portal_preflight;
#[path = "graph_weighted/prepared.rs"]
mod prepared;
#[path = "graph_types/projected_paths.rs"]
mod projected_paths;
#[path = "graph_types/record_codec.rs"]
mod record_codec;
#[path = "graph_types/record_frame.rs"]
mod record_frame;
#[path = "graph_types/reference_order.rs"]
mod reference_order;
#[path = "graph_types/refs.rs"]
mod refs;
#[path = "graph_types/refs_cost.rs"]
mod refs_cost;
#[path = "graph_types/reserved.rs"]
mod reserved;
#[path = "graph_guide/runner.rs"]
mod runner;
#[path = "graph_weighted/security.rs"]
mod security;
#[path = "graph_table/semantics.rs"]
mod semantics;
#[path = "graph_table/shared_entity.rs"]
mod shared_entity;
#[path = "graph_table/shared_entity_fixture.rs"]
mod shared_entity_fixture;
#[path = "graph_table/shared_entity_runtime.rs"]
mod shared_entity_runtime;
#[path = "graph_table/shared_entity_wire.rs"]
mod shared_entity_wire;
#[path = "graph_table/shortest_search.rs"]
mod shortest_search;
#[path = "graph_types/storage.rs"]
mod storage;
#[path = "graph_table/tie_order.rs"]
mod tie_order;
#[path = "graph_weighted/validation_equivalence.rs"]
mod validation_equivalence;
#[path = "graph_table/view_dependencies.rs"]
mod view_dependencies;
#[path = "graph_weighted/views.rs"]
mod views;
