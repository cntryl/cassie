// types: one suite per subsystem; shared fixtures stay in support/.

use cassie_test_support::support_composite_types;
use cassie_test_support::support_enum_types;
use cassie_test_support::support_pgwire;
use cassie_test_support::support_sql;
use cassie_test_support::support_sql_fixture;
use cassie_test_support::support_sql_script;
use cassie_test_support::support_type_metadata_contract;

#[path = "support/read_equivalence.rs"]
mod support_read_equivalence;
#[path = "support/time_series_evidence.rs"]
mod support_time_series_evidence;

#[path = "composite_types/array_parameters.rs"]
mod array_parameters;
#[path = "composite_types/array_wire.rs"]
mod array_wire;
#[path = "composite_types/arrays.rs"]
mod arrays;
#[path = "domain_models/time_series/queries/calendar_dashboard.rs"]
mod calendar_dashboard;
#[path = "domain_types/cast_wire.rs"]
mod cast_wire;
#[path = "domain_models/time_series/queries/column_time_series_read_equivalence.rs"]
mod column_time_series_read_equivalence;
#[path = "composite_types/alter.rs"]
mod composite_types_alter;
#[path = "composite_types/catalogs.rs"]
mod composite_types_catalogs;
#[path = "composite_types/ddl.rs"]
mod composite_types_ddl;
#[path = "composite_types/persistence.rs"]
mod composite_types_persistence;
#[path = "composite_types/transactions.rs"]
mod composite_types_transactions;
#[path = "composite_types/values.rs"]
mod composite_types_values;
#[path = "composite_types/wire.rs"]
mod composite_types_wire;
#[path = "enum_types/constraints.rs"]
mod constraints;
#[path = "domain_types/definition.rs"]
mod definition;
#[path = "composite_types/definitions.rs"]
mod definitions;
#[path = "composite_types/dependencies.rs"]
mod dependencies;
#[path = "domain_types/dependents.rs"]
mod dependents;
#[path = "domain_types/alter.rs"]
mod domain_types_alter;
#[path = "domain_types/catalogs.rs"]
mod domain_types_catalogs;
#[path = "domain_types/ddl.rs"]
mod domain_types_ddl;
#[path = "domain_types/persistence.rs"]
mod domain_types_persistence;
#[path = "domain_types/wire.rs"]
mod domain_types_wire;
#[path = "domain_types/enforcement.rs"]
mod enforcement;
#[path = "enum_types/alter.rs"]
mod enum_types_alter;
#[path = "enum_types/catalogs.rs"]
mod enum_types_catalogs;
#[path = "enum_types/ddl.rs"]
mod enum_types_ddl;
#[path = "enum_types/persistence.rs"]
mod enum_types_persistence;
#[path = "enum_types/transactions.rs"]
mod enum_types_transactions;
#[path = "enum_types/values.rs"]
mod enum_types_values;
#[path = "enum_types/wire.rs"]
mod enum_types_wire;
#[path = "composite_types/field_carriers.rs"]
mod field_carriers;
#[path = "composite_types/field_typing.rs"]
mod field_typing;
#[path = "enum_types/indexes.rs"]
mod indexes;
#[path = "types/issues/arrays.rs"]
mod issues_arrays;
#[path = "types/issues/casts.rs"]
mod issues_casts;
#[path = "types/issues/character.rs"]
mod issues_character;
#[path = "types/issues/edge_values.rs"]
mod issues_edge_values;
#[path = "types/issues/enum_domains.rs"]
mod issues_enum_domains;
#[path = "types/issues/json.rs"]
mod issues_json;
#[path = "types/issues/json_paths.rs"]
mod issues_json_paths;
#[path = "types/issues/json_storage.rs"]
mod issues_json_storage;
#[path = "types/issues/literals.rs"]
mod issues_literals;
#[path = "types/issues/literals_2.rs"]
mod issues_literals_2;
#[path = "types/issues/nullif_types.rs"]
mod issues_nullif_types;
#[path = "types/issues/old_array_values.rs"]
mod issues_old_array_values;
#[path = "types/issues/sql_json.rs"]
mod issues_sql_json;
#[path = "types/issues/stored_values_restart.rs"]
mod issues_stored_values_restart;
#[path = "types/issues/temporal.rs"]
mod issues_temporal;
#[path = "types/issues/temporal_2.rs"]
mod issues_temporal_2;
#[path = "types/issues/text_functions.rs"]
mod issues_text_functions;
#[path = "types/issues/type_changes.rs"]
mod issues_type_changes;
#[path = "types/issues/typed_defaults.rs"]
mod issues_typed_defaults;
#[path = "types/issues/types.rs"]
mod issues_types;
#[path = "types/issues/types_2.rs"]
mod issues_types_2;
#[path = "types/issues/untyped_literal_places.rs"]
mod issues_untyped_literal_places;
#[path = "composite_types/json_conversion.rs"]
mod json_conversion;
#[path = "composite_types/ordering.rs"]
mod ordering;
#[path = "composite_types/records.rs"]
mod records;
#[path = "enum_types/resolution.rs"]
mod resolution;
#[path = "domain_models/time_series/rollups/boolean_predicates.rs"]
mod rollup_boolean_predicates;
#[path = "domain_models/time_series/rollups/filtered_rollup_roundtrip.rs"]
mod rollup_filtered_roundtrip;
#[path = "domain_models/time_series/rollups/nested_aggregate_match.rs"]
mod rollup_nested_aggregate_match;
#[path = "domain_models/time_series/rollups/rollup_staged_writes.rs"]
mod rollup_staged_writes;
#[path = "composite_types/row_types.rs"]
mod row_types;
#[path = "enum_types/runtime/arrays.rs"]
mod runtime_arrays;
#[path = "enum_types/runtime/casts.rs"]
mod runtime_casts;
#[path = "enum_types/runtime/comparison.rs"]
mod runtime_comparison;
#[path = "enum_types/runtime/conditionals.rs"]
mod runtime_conditionals;
#[path = "enum_types/runtime/functions.rs"]
mod runtime_functions;
#[path = "domain_models/time_series/indexes/time_series_bounded_reads.rs"]
mod time_series_bounded_reads;
#[path = "domain_models/time_series/indexes/time_series_every_timestamp.rs"]
mod time_series_every_timestamp;
#[path = "domain_models/time_series/indexes/time_series_index_completeness.rs"]
mod time_series_index_completeness;
#[path = "domain_models/time_series/indexes/time_series_indexes/mod.rs"]
mod time_series_indexes;
#[path = "domain_models/time_series/mixed_workload.rs"]
mod time_series_mixed_workload;
#[path = "domain_models/time_series/indexes/time_series_page_reads.rs"]
mod time_series_page_reads;
#[path = "domain_models/time_series/partitions/time_series_partition_delimiters.rs"]
mod time_series_partition_delimiters;
#[path = "domain_models/time_series/qualification.rs"]
mod time_series_qualification;
#[path = "domain_models/time_series/retention/time_series_retention.rs"]
mod time_series_retention;
#[path = "domain_models/time_series/rollups/time_series_rollups/mod.rs"]
mod time_series_rollups;
#[path = "domain_models/time_series/indexes/time_series_typed_columns.rs"]
mod time_series_typed_columns;
#[path = "composite_types/upsert.rs"]
mod upsert;
#[path = "domain_types/view_cast_rewrite.rs"]
mod view_cast_rewrite;
#[path = "composite_types/view_dependents.rs"]
mod view_dependents;
#[path = "enum_types/views.rs"]
mod views;
#[path = "composite_types/whole_row_json.rs"]
mod whole_row_json;
#[path = "composite_types/whole_row_names.rs"]
mod whole_row_names;
