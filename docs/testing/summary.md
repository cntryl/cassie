# Inventory summary

Generated from `inventory.json`. Counts describe source declarations and static registrations, not test outcomes.

| Measure | Count |
| --- | ---: |
| Files under `tests/` | 2297 |
| Rust files | 2265 |
| Rust test declarations | 15191 |
| Static Rust registration instances | 15199 |
| Cargo test targets | 17 |
| Reconciled backfill names | 117 |
| Unregistered Rust declarations | 0 |
| Unresolved module paths | 0 |
| Duplicate registered test identities | 0 |
| Repeated module registrations | 0 |
| Files with a reviewed physical placement | 2042 |
| Existing files over their line limit | 2 |
| Destination name conflicts | 0 |

Registration instances count each executable owner of a source declaration. Shared fixture self-tests have one library owner; `cfg` expressions are not evaluated.

## Existing tests by owner

Each declaration appears on one owner page. Shared helper tests appear under `support`; their individual suite instances are retained in the JSON.

| Owner | Source declarations | Review required |
| --- | ---: | ---: |
| [bench_diagnostics](inventory/bench_diagnostics.md) | 97 | 0 |
| [cassie_test_support](inventory/cassie_test_support.md) | 6 | 0 |
| [catalog_security](inventory/catalog_security.md) | 1324 | 0 |
| [compatibility](inventory/compatibility.md) | 583 | 0 |
| [configuration_isolated](inventory/configuration_isolated.md) | 9 | 0 |
| [everyday_queries](inventory/everyday_queries.md) | 49 | 0 |
| [graph](inventory/graph.md) | 503 | 0 |
| [native_wal_background](inventory/native_wal_background.md) | 1 | 0 |
| [pgwire](inventory/pgwire.md) | 3059 | 0 |
| [search](inventory/search.md) | 546 | 0 |
| [server](inventory/server.md) | 182 | 0 |
| [sql_grammar](inventory/sql_grammar.md) | 1658 | 0 |
| [sql_mutations](inventory/sql_mutations.md) | 1975 | 0 |
| [sql_queries](inventory/sql_queries.md) | 3359 | 0 |
| [storage_indexes](inventory/storage_indexes.md) | 868 | 0 |
| [types](inventory/types.md) | 972 | 0 |

## Cargo targets

Each suite's Cargo target and source root are recorded here.

| Cargo target | Root |
| --- | --- |
| `behavior` | `crates/cassie-storage/tests/behavior.rs` |
| `bench_diagnostics` | `tests/bench_diagnostics.rs` |
| `cassie_test_support` | `tests/support/pgwire_helpers/lib.rs` |
| `catalog_security` | `tests/catalog_security.rs` |
| `compatibility` | `tests/compatibility.rs` |
| `configuration_isolated` | `tests/configuration_isolated.rs` |
| `everyday_queries` | `tests/everyday_queries.rs` |
| `graph` | `tests/graph.rs` |
| `native_wal_background` | `tests/native_wal_background.rs` |
| `pgwire` | `tests/pgwire.rs` |
| `search` | `tests/search.rs` |
| `server` | `tests/server.rs` |
| `sql_grammar` | `tests/sql_grammar.rs` |
| `sql_mutations` | `tests/sql_mutations.rs` |
| `sql_queries` | `tests/sql_queries.rs` |
| `storage_indexes` | `tests/storage_indexes.rs` |
| `types` | `tests/types.rs` |

## Files to split

Root Cargo suites have a 12,000 line limit. Other Rust files have a 1,000 line limit.

- `tests/sql_queries/issues/subqueries.rs`
- `tests/types/issues/json.rs`

## Proposed groups requiring size review

These groups already exceed 800 lines of test bodies, before imports and helpers. Split further if the complete file would exceed 1,000 lines.

| Proposed file | Test body lines | Tests |
| --- | ---: | ---: |
| `tests/analytics/read_models/bounded_joins.rs` | 803 | 13 |
| `tests/catalog_security/catalogs/types/catalog_discovery/semantics.rs` | 836 | 28 |
| `tests/catalog_security/catalogs/types/object_identity/user_routines.rs` | 825 | 52 |
| `tests/compatibility/lifecycle/indexes/pgvector_profile.rs` | 825 | 10 |
| `tests/compatibility/lifecycle/tables/table_forms/semantics.rs` | 822 | 16 |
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
| `tests/pgwire_extended/types/json/operator_overload/semantics.rs` | 828 | 30 |
| `tests/pgwire_extended/types/numeric/numeric_metadata.rs` | 804 | 17 |
| `tests/pgwire_extended/types/temporal/binary.rs` | 897 | 13 |
| `tests/planner_controls/planning/execution_result_cache.rs` | 817 | 19 |
| `tests/sql_mutations/insert/insert_values.rs` | 840 | 20 |
| `tests/sql_queries/aggregates/windows/aggregate_query/semantics.rs` | 875 | 24 |
| `tests/sql_queries/functions/math/math_functions.rs` | 855 | 57 |
| `tests/sql_queries/functions/temporal/temporal_functions.rs` | 816 | 58 |
| `tests/sql_queries/issues/names.rs` | 844 | 38 |
| `tests/sql_queries/issues/subqueries.rs` | 929 | 26 |
| `tests/sql_queries/joins/semantics.rs` | 827 | 13 |
| `tests/types/issues/json.rs` | 984 | 38 |
| `tests/vector_embeddings/embeddings/embedding_workloads.rs` | 840 | 39 |

## Backfill authoring status

Each item links to a registered assertion in the backfill list. Authoring status and Cassie execution status are separate.

| Status | Names |
| --- | ---: |
| `authored` | 103 |
| `existing_equivalent` | 13 |
| `oracle_corrected` | 1 |
