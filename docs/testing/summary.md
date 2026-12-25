# Inventory summary

Generated from `inventory.json`. Counts describe source declarations and static registrations, not test outcomes.

| Measure | Count |
| --- | ---: |
| Files under `tests/` | 2312 |
| Rust files | 2280 |
| Rust test declarations | 14770 |
| Static Rust registration instances | 14807 |
| Cargo test targets | 46 |
| Reconciled backfill names | 117 |
| Unregistered Rust declarations | 0 |
| Unresolved module paths | 0 |
| Duplicate registered test identities | 0 |
| Repeated module registrations | 0 |
| Files with a reviewed physical placement | 1263 |
| Existing files over their line limit | 0 |
| Destination name conflicts | 0 |

Registration instances count each executable owner of a source declaration. Shared fixture self-tests have one library owner; `cfg` expressions are not evaluated.

## Existing tests by owner

Each declaration appears on one owner page. Shared helper tests appear under `support`; their individual suite instances are retained in the JSON.

| Owner | Source declarations | Review required |
| --- | ---: | ---: |
| [analytics](inventory/analytics.md) | 242 | 0 |
| [bench_diagnostics](inventory/bench_diagnostics.md) | 81 | 1 |
| [bench_operations](inventory/bench_operations.md) | 16 | 0 |
| [catalog_security](inventory/catalog_security.md) | 675 | 0 |
| [columnar_surface](inventory/columnar_surface.md) | 102 | 0 |
| [compatibility](inventory/compatibility.md) | 583 | 0 |
| [composite_types](inventory/composite_types.md) | 247 | 0 |
| [configuration_isolated](inventory/configuration_isolated.md) | 19 | 0 |
| [constraint_ingress](inventory/constraint_ingress.md) | 3 | 0 |
| [domain_models](inventory/domain_models.md) | 119 | 0 |
| [domain_types](inventory/domain_types.md) | 195 | 0 |
| [enum_types](inventory/enum_types.md) | 189 | 0 |
| [everyday_queries](inventory/everyday_queries.md) | 49 | 0 |
| [executor](inventory/executor.md) | 118 | 0 |
| [expression_index_upsert](inventory/expression_index_upsert.md) | 4 | 0 |
| [graph_guide](inventory/graph_guide.md) | 13 | 0 |
| [graph_table](inventory/graph_table.md) | 197 | 0 |
| [graph_types](inventory/graph_types.md) | 156 | 0 |
| [graph_weighted](inventory/graph_weighted.md) | 118 | 0 |
| [json_writes](inventory/json_writes.md) | 21 | 0 |
| [metrics](inventory/metrics.md) | 58 | 0 |
| [native_wal_background](inventory/native_wal_background.md) | 1 | 1 |
| [null_safe_predicates](inventory/null_safe_predicates.md) | 65 | 0 |
| [parser_types](inventory/parser_types.md) | 406 | 0 |
| [pgwire_catalogs](inventory/pgwire_catalogs.md) | 605 | 0 |
| [pgwire_core](inventory/pgwire_core.md) | 207 | 0 |
| [pgwire_extended](inventory/pgwire_extended.md) | 1487 | 0 |
| [pgwire_grammar](inventory/pgwire_grammar.md) | 1252 | 8 |
| [pgwire_types](inventory/pgwire_types.md) | 1857 | 0 |
| [planner_controls](inventory/planner_controls.md) | 145 | 0 |
| [query_scan_controls](inventory/query_scan_controls.md) | 63 | 3 |
| [relational_qualification](inventory/relational_qualification.md) | 78 | 0 |
| [rest](inventory/rest.md) | 111 | 0 |
| [search](inventory/search.md) | 220 | 0 |
| [sql_contextual_literals](inventory/sql_contextual_literals.md) | 7 | 0 |
| [sql_derived_sources](inventory/sql_derived_sources.md) | 18 | 0 |
| [sql_exists_subqueries](inventory/sql_exists_subqueries.md) | 87 | 0 |
| [sql_mutations](inventory/sql_mutations.md) | 1601 | 0 |
| [sql_queries](inventory/sql_queries.md) | 2519 | 0 |
| [sql_relation_identifiers](inventory/sql_relation_identifiers.md) | 8 | 0 |
| [sql_set_operations](inventory/sql_set_operations.md) | 15 | 0 |
| [storage_indexes](inventory/storage_indexes.md) | 443 | 0 |
| [support](inventory/support.md) | 27 | 0 |
| [temporal_predicate_literals](inventory/temporal_predicate_literals.md) | 1 | 0 |
| [time_series_float_partitions](inventory/time_series_float_partitions.md) | 1 | 0 |
| [vector_embeddings](inventory/vector_embeddings.md) | 341 | 0 |

## Cargo targets

Each suite's Cargo target and source root are recorded here.

| Cargo target | Root |
| --- | --- |
| `analytics` | `tests/analytics.rs` |
| `bench_diagnostics` | `tests/bench_diagnostics.rs` |
| `bench_operations` | `tests/bench_operations.rs` |
| `cassie_test_support` | `tests/support/pgwire_helpers/lib.rs` |
| `catalog_security` | `tests/catalog_security.rs` |
| `columnar_surface` | `tests/columnar_surface.rs` |
| `compatibility` | `tests/compatibility.rs` |
| `composite_types` | `tests/composite_types.rs` |
| `configuration_isolated` | `tests/configuration_isolated.rs` |
| `constraint_ingress` | `tests/constraint_ingress.rs` |
| `domain_models` | `tests/domain_models.rs` |
| `domain_types` | `tests/domain_types.rs` |
| `enum_types` | `tests/enum_types.rs` |
| `everyday_queries` | `tests/everyday_queries.rs` |
| `executor` | `tests/executor.rs` |
| `expression_index_upsert` | `tests/expression_index_upsert.rs` |
| `graph_guide` | `tests/graph_guide.rs` |
| `graph_table` | `tests/graph_table.rs` |
| `graph_types` | `tests/graph_types.rs` |
| `graph_weighted` | `tests/graph_weighted.rs` |
| `json_writes` | `tests/json_writes.rs` |
| `metrics` | `tests/metrics.rs` |
| `native_wal_background` | `tests/native_wal_background.rs` |
| `null_safe_predicates` | `tests/null_safe_predicates.rs` |
| `parser_types` | `tests/parser_types.rs` |
| `pgwire_catalogs` | `tests/pgwire_catalogs.rs` |
| `pgwire_core` | `tests/pgwire_core.rs` |
| `pgwire_extended` | `tests/pgwire_extended.rs` |
| `pgwire_grammar` | `tests/pgwire_grammar.rs` |
| `pgwire_types` | `tests/pgwire_types.rs` |
| `planner_controls` | `tests/planner_controls.rs` |
| `query_scan_controls` | `tests/query_scan_controls.rs` |
| `relational_qualification` | `tests/relational_qualification.rs` |
| `rest` | `tests/rest.rs` |
| `search` | `tests/search.rs` |
| `sql_contextual_literals` | `tests/sql_contextual_literals.rs` |
| `sql_derived_sources` | `tests/sql_derived_sources.rs` |
| `sql_exists_subqueries` | `tests/sql_exists_subqueries.rs` |
| `sql_mutations` | `tests/sql_mutations.rs` |
| `sql_queries` | `tests/sql_queries.rs` |
| `sql_relation_identifiers` | `tests/sql_relation_identifiers.rs` |
| `sql_set_operations` | `tests/sql_set_operations.rs` |
| `storage_indexes` | `tests/storage_indexes.rs` |
| `temporal_predicate_literals` | `tests/temporal_predicate_literals.rs` |
| `time_series_float_partitions` | `tests/time_series_float_partitions.rs` |
| `vector_embeddings` | `tests/vector_embeddings.rs` |

## Files to split

Root Cargo suites have a 12,000 line limit. Other Rust files have a 1,000 line limit.

None.

## Proposed groups requiring size review

These groups already exceed 800 lines of test bodies, before imports and helpers. Split further if the complete file would exceed 1,000 lines.

| Proposed file | Test body lines | Tests |
| --- | ---: | ---: |
| `tests/analytics/read_models/bounded_joins.rs` | 803 | 13 |
| `tests/catalog_security/catalogs/types/catalog_discovery/semantics.rs` | 824 | 28 |
| `tests/catalog_security/catalogs/types/object_identity/user_routines.rs` | 825 | 52 |
| `tests/compatibility/lifecycle/indexes/pgvector_profile.rs` | 825 | 10 |
| `tests/compatibility/lifecycle/tables/table_forms/semantics.rs` | 818 | 16 |
| `tests/executor/commands/semantics.rs` | 804 | 13 |
| `tests/parser_types/grammar/expressions/semantics.rs` | 813 | 37 |
| `tests/parser_types/grammar/indexes/semantics.rs` | 905 | 30 |
| `tests/pgwire_extended/functions/math/math.rs` | 908 | 16 |
| `tests/pgwire_extended/functions/math/overload_errors.rs` | 860 | 17 |
| `tests/pgwire_extended/grammar/bytea_functions_parameters.rs` | 895 | 11 |
| `tests/pgwire_extended/grammar/scalar_batch_09.rs` | 821 | 45 |
| `tests/pgwire_extended/grammar/values_casts_uuid.rs` | 849 | 24 |
| `tests/pgwire_extended/type_resolution/output_source_seams.rs` | 812 | 14 |
| `tests/pgwire_extended/types/bit_bytea/casts_int8.rs` | 812 | 45 |
| `tests/pgwire_extended/types/json/operator_overload/semantics.rs` | 810 | 30 |
| `tests/pgwire_extended/types/temporal/binary.rs` | 897 | 13 |
| `tests/planner_controls/planning/execution_result_cache.rs` | 817 | 19 |
| `tests/planner_controls/planning/planner_physical.rs` | 807 | 20 |
| `tests/sql_mutations/insert/insert_values.rs` | 840 | 20 |
| `tests/sql_queries/aggregates/windows/aggregate_query/semantics.rs` | 875 | 24 |
| `tests/sql_queries/functions/math/math_functions.rs` | 850 | 57 |
| `tests/sql_queries/functions/temporal/temporal_functions.rs` | 816 | 58 |
| `tests/sql_queries/joins/semantics.rs` | 827 | 13 |
| `tests/vector_embeddings/embeddings/embedding_workloads.rs` | 821 | 38 |

## Backfill authoring status

Each item links to a registered assertion in the backfill list. Authoring status and Cassie execution status are separate.

| Status | Names |
| --- | ---: |
| `authored` | 103 |
| `existing_equivalent` | 13 |
| `oracle_corrected` | 1 |
