// Integration suite: the GRAPH_TABLE table source (#1256, #1257).
// Subsystem files live under `graph_table/`; shared fixtures stay in `support/`.

use cassie_test_support::support_pgwire;
use cassie_test_support::support_sql;
use cassie_test_support::support_sql_fixture;
use cassie_test_support::support_type_metadata_contract;

#[path = "support/graph_oracle/mod.rs"]
mod graph_oracle;

#[path = "support/graph_view_fixture.rs"]
mod graph_view_fixture;

#[path = "graph_table/world.rs"]
mod world;

#[path = "graph_table/exact_reads.rs"]
mod exact_reads;

#[path = "graph_table/transactions.rs"]
mod transactions;

#[path = "graph_table/composition.rs"]
mod composition;

#[path = "graph_table/resources.rs"]
mod resources;

#[path = "graph_table/semantics.rs"]
mod semantics;

#[path = "graph_table/matrix.rs"]
mod matrix;

#[path = "graph_table/wire.rs"]
mod wire;

#[path = "graph_table/paths.rs"]
mod paths;

#[path = "graph_table/database_scope.rs"]
mod database_scope;

#[path = "graph_table/persistence.rs"]
mod persistence;

#[path = "graph_table/variants.rs"]
mod variants;

#[path = "graph_table/fast_reads.rs"]
mod fast_reads;

#[path = "graph_table/cost_curves.rs"]
mod cost_curves;

#[path = "graph_table/shortest_search.rs"]
mod shortest_search;

#[path = "graph_table/cancellation.rs"]
mod cancellation;

#[path = "graph_table/tie_order.rs"]
mod tie_order;

#[path = "graph_table/overlay_probes.rs"]
mod overlay_probes;

#[path = "graph_table/path_match_identity.rs"]
mod path_match_identity;

#[path = "graph_table/label_properties.rs"]
mod label_properties;

#[path = "graph_table/endpoint_indexes.rs"]
mod endpoint_indexes;

#[path = "graph_table/view_dependencies.rs"]
mod view_dependencies;

#[path = "graph_table/cte_view_dependencies.rs"]
mod cte_view_dependencies;

#[path = "graph_table/portal_preflight.rs"]
mod portal_preflight;

#[path = "graph_table/shared_entity_fixture.rs"]
mod shared_entity_fixture;

#[path = "graph_table/shared_entity.rs"]
mod shared_entity;

#[path = "graph_table/shared_entity_runtime.rs"]
mod shared_entity_runtime;

#[path = "graph_table/shared_entity_wire.rs"]
mod shared_entity_wire;
